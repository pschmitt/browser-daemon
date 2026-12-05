# Browser Daemon Node

Temporarily register your own running browser with the daemon, share selected
tabs, and optionally let trusted daemon clients control them. Chromium uses
`chrome.debugger`. Firefox supports DOM control without a helper, or trusted
pointer/keyboard input and content evaluation through the optional Linux native
companion.

The build and release layout follows the rbw fork: shared Manifest V3 source,
engine-specific manifests, a Python build without npm dependencies, the version
from the daemon's `Cargo.toml` (one version for both), and AMO/CRX signing in CI.

## Allowed daemon URLs

The extension refuses every daemon until its exact origin appears on an
explicit allowlist. HTTPS is required except for explicitly listed loopback
development origins. Wildcards, credentials, paths, queries and fragments are
not accepted. The allowlist is checked before pairing, dashboard integration,
registration, automatic reconnect and tab commands. Removing an active daemon
from policy ends its connection and sharing.

Administrators set `allowedDaemonOriginsMode` in `storage.managed`: `custom`
uses `allowedDaemonOrigins`, while `auto` bootstraps from the configured
`daemonDiscoveryOrigin`. The daemon returns its configured cluster endpoints at
`/api/extension/config`, then sends updated lists over the existing extension
WebSocket heartbeat. HTTPS and exact origins are still required. Chromium
uses the bundled managed-storage schema; Firefox uses a managed-storage
manifest. Managed policy is read-only in the popup, where its current list is
still shown. Once managed policy has been seen, missing or broken policy blocks
connections rather than falling back to local settings. Unmanaged installations
can choose automatic discovery or explicitly edit **Allowed daemons** in the
extension's setup page. No origins are trusted by default.

## Pair from the dashboard

Pick the daemon in the extension and click **Pair** once to
grant access to that site. Then click **Pair browser** under **Nodes → Add a
node** on the signed-in HTTPS dashboard. An extension tab opens for your local
approval; name the browser and click **Connect**, then switch on the tabs to
share. No terminal command or code copying is needed.

Only the configured daemon gets a small content-script pairing bridge. It
accepts discovery and pairing requests from its top-level dashboard pages,
never tab-control commands. Each request still requires approval in the
extension's own UI. Codes stay in memory, expire in five minutes, and are bound
to this installation's extension origin. Dashboard pairing requires a valid
sign-in cookie, the daemon's HTTPS Origin, and a same-origin browser fetch;
bearer viewer tokens alone cannot pair.

URL/name drafts save immediately. Code and tab-selection drafts and the last
12 connection events live only in `storage.session`, across popup closes but
not browser restarts; code drafts expire after five minutes. Active grants are
not restored. **Open setup in a tab** gives a stable page for permission prompts.

## Remembered browsers and key expiry

Select **Disable key expiry** on
the dashboard and approve that choice in the extension. The daemon stores a
hash of a random browser-only key in `browser-keys.json` (mode 0600). The key
itself stays in the extension's local storage; it is bound to the extension
origin and browser type and can only register that browser, never act as a peer
or control another node. Its stable node entry remains visible while offline.

The extension reconnects on startup or within a minute after a network failure.
Tab grants are not persisted or automatically restored: choose tabs again after
a restart/reconnection. **Stop sharing** and the stop shortcut pause automatic
reconnect; **Reconnect remembered browser** resumes it. **Forget browser** while
connected or **Forget browser and revoke key** on the dashboard revokes the key.
The dashboard can revoke offline remembered browsers too. Pairing codes still
expire in five minutes. Manual pairing uses `extension pair --remember`; a
memory-only connection with no time limit uses `--lifetime-secs 0` instead.

## Shared sound

**Share sound** is on by default in the owner's extension. Use **Audio on/off** in
its handoff view. Sound comes from audio/video elements in the viewed tab,
including permitted embedded frames and open shadow roots. Other tabs, the
microphone, and desktop audio are never captured. Local playback stays intact.
The viewer may need to click the live view once to permit browser playback.

This media-element capture works without Firefox's native companion. Installation
requests access to web pages so the extension can capture their media. It does not capture standalone Web Audio graphs, protected
media, or inaccessible frames. Extension session recordings remain silent.
Sound sharing defaults on and is independent of remote control: view-only
clients can listen unless the owner disables it. A saved off setting stays off. Closing the last listening view,
unsharing the tab, or disabling sound stops capture; a twenty-second lease
also stops it if the extension worker disappears. PCM stereo is relayed through
the existing authenticated, tab-scoped live-view connection, with bounded
buffering and backpressure.

## File transfer in live views

Enable **File transfer** in the owner's extension and grant the requested site
access. File transfers require a tab shared with **Remote control**. The
handoff view uses its normal file picker, drag-and-drop area and download tray:

* Choose files in the handoff view when the page asks for them, or drop files
  onto a file input or drop zone. Files are sent in bounded chunks and created
  inside the selected page; no paths on the owner's machine are accepted.
* Downloads started by input in the controlling view appear in its download
  tray. This includes server attachments and page-generated blob/data links.
  The **Save** action saves the shared copy on the viewer's device; **Remove**
  removes that shared copy. Firefox also keeps the browser's normal local
  download for server attachments.
* The per-file limit is **1 GiB**, matching regular handoff uploads. Extension
  transfers have a **2 GiB** aggregate buffer budget, up to 32 pending uploads,
  and up to 64 cached downloads. Download copies expire after 15 minutes;
  inactive uploads expire after five minutes.

Upload/drop events use the page's File and DataTransfer APIs; page applications
that demand native trusted drop events may reject them. File inputs in embedded
frames and open shadow roots are supported. Navigation that replaces the target
cancels the upload instead of applying it to a different field. Unsharing,
revoking control, disabling file transfer, or disconnecting clears transfers;
page helpers also stop after a twenty-second lease if their worker disappears.
No microphone, arbitrary local files, or another tab's downloads are exposed.

## Install and pair manually

1. Build with `python3 browser/build.py` (or download the CI artifacts).
   Chromium: load `browser/dist/chromium` unpacked at `chrome://extensions`.
   Firefox development: load `browser/dist/firefox/manifest.json` temporarily
   at `about:debugging#/runtime/this-firefox`. Normal Firefox installation
   requires the AMO-signed XPI from the release workflow.
2. Run a daemon built from this source. It must have a cluster secret for pairing.
   The extension needs an HTTPS daemon URL; loopback HTTP is allowed for local
   development. The endpoint must be reachable from the browser. Existing
   reverse-proxy login pages must not intercept `/api/extension/connect`: this
   one endpoint authenticates its first WebSocket message instead. Keep the
   rest of the API behind the usual authentication.
3. Open the extension. Copy its **exact extension origin** into the command
   shown there, using your daemon URL and secret file:

   ```text
   browser-daemon --url https://YOUR-DAEMON --secret-file /PATH/TO/SECRET extension pair --origin ORIGIN-FROM-POPUP
   ```

   Copy the returned `code` directly into the extension. Treat it as a secret;
   do not paste it into an agent conversation. It is single use and expires
   after five minutes. `--lifetime-secs` sets the registration lifetime
   (default 3600, minimum 60, maximum 28800 seconds).
4. Enter the daemon URL and a browser name, then connect. Switch on the tabs to
   share; changes apply at once. **Remote control** is off by default.
5. The browser appears alongside regular nodes in **Nodes**. Its shared tabs
   form one session in **Sessions**, with the same preview and tab strip as a
   managed browser. **Take over** opens the regular `/handoff/` view, which
   speaks CDP to the tab over the daemon's relay socket
   (`/api/extension/nodes/<id>/tabs/<tab>/cdp`): a pushed screencast and input
   that does not wait for answers, as for managed browsers. Chromium answers from
   the tab's debugger; Firefox emulates the subset the view uses (frames captured
   on change, input through the companion or DOM actions). View-only grants get
   frames and page state only. Shared browsers keep their owner's window size,
   user agent and pages: the view neither resizes nor injects anything. Node
   actions disconnect the browser or revoke its remembered key. Old
   `/extension/` links redirect to these views.

**Share all tabs** (on by default) shares every tab as soon as the browser
connects, and every tab opened afterwards; the browser shows up as a node and a
session right away, even before it has a shareable page. Turn it off to choose
tabs one by one (and **Share new tabs** for new ones). **Remote control**
applies to every shared tab at once; with it, a controller may also open tabs,
including the browser's first one (`open` with tab 0). Private tabs,
browser/extension pages, any allowed daemon's pages, and localhost pages are
never shared. Sharing
belongs to the tab and follows it across navigations and sites. While a shared
tab shows a page that must never be shared, it is paused: unlisted, its live
views closed, nothing read from it or sent to it, until it shows a shareable
page again. The toolbar icon's dot shows the
connection: orange while a client views, red while it may control.

**Stop sharing**, **Ctrl+Shift+Period**, expiry, socket loss, browser restart,
remote disconnect, and Chromium's **Cancel debugging** bar all revoke access.
Temporary browsers require another pairing code or dashboard approval to reconnect.
Remembered browsers use their revocable key. Tab grants and pairing codes are
never restored from persistent storage.

## Per tab: badge, toggle and agent tabs

The toolbar badge is per tab. **ON** marks a shared tab: red with remote
control, green view only. **RUN** replaces it while a client command runs on
the tab. It disappears when the tab is not shared. There is no WAIT: the
daemon never tells the extension that a client waits for a person.

To share or take back the tab in front without opening the popup, use the
**Share this tab with browser-daemon** / **Stop sharing this tab** entry in the
page menu (Firefox: tab menu too) or the toolbar button's menu, the shortcut
**Ctrl+Shift+Comma** (change it in the browser's shortcut settings), or the
**This tab** switch at the top of the popup. Taking a tab back ends commands
still running on it (the client gets an error at once) and detaches the debugger.
These apply to the one tab, also under **Share all tabs**.

Tabs a client opens (the `open` action, and popups or new tabs of such a tab)
are agent tabs, not the owner's:

* They open in the background and never take focus.
* **Group agent tabs** (on): they go into one collapsed tab group, "Agents", per
  window, placed at the start of the tab strip after pinned tabs. A tab you
  drag out of the group, or unshare, stays out and is yours from then on.
  Needs the tab groups API (Chromium 89+, Firefox 139+; the Firefox build requires
  142). Without it (Firefox for Android) tabs stay ungrouped.
* **Close idle agent tabs**: after 10 (default), 30 or 60 minutes, or never, an
  agent tab that no client command, live view, recording or sound capture, and
  you (the tab in front counts), have touched is closed. A tab is never closed
  while a command runs on it. Your own tabs, shared or not, are never closed.
  A check runs every minute; after the machine wakes from suspend the idle
  time starts again.

Both settings are in the popup's Settings and saved in the browser. Managed
policy covers only the allowed daemons, so these stay a local choice. Which
tabs are agent tabs is kept in `storage.session` and lost with the browser session.

## Firefox trusted input

Install the companion for the current Linux user:

```text
python3 browser/install.py
```

This copies the standard-library Python host to
`~/.local/lib/browser-daemon-node/companion.py` and registers its native messaging
manifest in `~/.mozilla/native-messaging-hosts/`. It does not edit a Firefox
profile. Python 3 must be on the browser's inherited PATH. Re-run the installer
when updating the extension/companion together.

Quit Firefox normally and restart it with the automation interface explicitly
enabled:

```text
MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1 firefox --remote-debugging-port 9222
```

Pair the extension. It connects to the installed companion automatically and
uses it for trusted control when Firefox was started with the Remote Agent
enabled. The popup can also enable or retry the companion manually. The popup
and remote node list report whether native control is connected.

The companion speaks WebDriver BiDi to Firefox's Remote Agent (standard
library Python, its own minimal WebSocket client). This startup setting enables
a powerful local Firefox automation interface: any local process can reach the
port, and system access lets it run privileged code. Keep it on loopback; do
not forward the port or add permissive `--remote-allow-hosts`/`-origins` flags.
For several Firefox processes, give each its own `--remote-debugging-port` and
set the matching `BROWSER_DAEMON_FIREFOX_PORT` (default 9222) for it. The
companion checks the session's Firefox PID against its own process ancestry and
refuses to act on another instance.

One fixed privileged script, run in a chrome context, resolves extension tab
IDs to Firefox's own BiDi browsing contexts. No matching by URL or active tab
is used. Commands then address that context directly (no window switching):
screenshots as JPEG, trusted input through `input.performActions`. Page code
(snapshots, selectors, evaluation) runs in a named BiDi sandbox: a realm with
the page's own principal, apart from the page's globals and without chrome
privileges. Script and arguments are data until evaluated there; the origin is
checked before the script body runs, and results come back as serialized
values. The caller cannot choose a context, sandbox, chrome scope or BiDi
method. Origin, expiry, and the independent companion grant table are checked
too. Closing the native pipe ends the BiDi session; it does not quit Firefox.

Without the companion, Firefox uses DOM clicks and form editing. Those events
are not trusted keyboard/pointer input, so some web apps will ignore them.
The live view labels this mode. Basic editing includes Backspace/Delete,
selection, arrow/Home/End keys and forward/backward focus traversal. Pointer
and keyboard input follow accessible embedded frames and open shadow roots;
selectors address the main document. Snapshots retain the top-level fields and
include a `frames` list. Browser shortcuts, native menus and sites requiring
trusted input still need the companion. Capture failures show a retry action;
all viewers of a Firefox tab share one capture loop.
Synthetic hover events can drive page handlers, but cannot set the browser's
native CSS `:hover` state.
Live views capture frames with Firefox's own `tabs.captureTab` (JPEG at CSS
pixels), which needs the `<all_urls>` permission; the companion's screenshots
are the fallback without it.

Chromium requires `debugger` permission at installation because Chrome does not
allow it as an optional permission. That installation permission does not share
any tab; the extension attaches a debugger only when an allowed shared-tab action
needs it. Site access permissions are requested from the popup when needed.

## CLI and agents

```text
browser-daemon extension list
browser-daemon extension command BROWSER_UUID TAB_ID snapshot
browser-daemon extension command BROWSER_UUID TAB_ID click '{"selector":"button.submit"}'
browser-daemon extension command BROWSER_UUID TAB_ID type '{"text":"hello"}'
browser-daemon extension revoke BROWSER_UUID
```

`browser-daemon mcp` exposes `browser_shared_nodes` and `browser_shared_command`.
The first discovers temporary nodes across the mesh, with their hosting daemon
and shared tab IDs. The second takes `browser`, `tab`, `action`, optional
`params`, and an optional hosting `daemon`. Screenshot results are MCP images.
These tools work alongside the existing managed-browser Playwright tools;
`browser_use` keeps its existing meaning. Restart the MCP process to discover
the new tools.

Actions: `screenshot`, `snapshot`, `click`, `type`, `select`, `key`, `scroll`,
`navigate`, `reload`, `back`, `forward`, `focus`, `close`. With a control grant,
Chromium also supports `cdp {method, params}` for explicitly allowed Runtime, DOM,
Input, Accessibility and page-inspection methods. Firefox's companion adds
`evaluate {script, args?}`; `script` is a JavaScript function body, e.g.
`return document.title;`. Without the companion, `evaluate` fails with a message
that says so. The MCP tool refuses unknown arguments and params instead of
ignoring them.

`click`, `type` and `select` take a point (`x`, `y`, CSS pixels of the top-level
viewport) or a target: `selector` (CSS), `name` (accessible name, label, text or
placeholder; exact matches first) or `element` (the `i` of a snapshot element),
optionally with `frame`, a frame ID from the snapshot. Without `frame`, a
selector or name is looked up in the top document, then in its frames. `select`
picks an option of a native `<select>` by `value`, `label` or `index` and fires
`input` and `change`; `key` with arrow keys and `type` on a focused `<select>`
change its option the same way.

`snapshot` lists each frame once, with the elements (tag, role, name, id, type,
`<select>` options, a rect relative to the frame's viewport) and the page text,
up to 150 elements and 8000 characters by default. `params.visible: true` keeps
the elements in the viewport, `frame` one frame, `limit` sets the number of
elements (at most 400) and `text: false` leaves out the text. The MCP screenshot
reply adds the scale between image pixels and CSS pixels.
`browser_shared_nodes` takes `name` and `url` filters and leaves favicons out
unless `favicons: true`.

### Censored screenshots

`screenshot` takes optional `params.censor`, a list of categories, and
`params.secrets`, a list of strings that must not show. With a non-empty
`censor`, the extension draws opaque black boxes over the matches in the page,
captures, and removes the boxes again (also after a failure; the page itself
removes them after 15 seconds if the extension stops). Works on view-only tabs.

* `passwords`: password fields. `cards`: `autocomplete=cc-*` fields, fields whose
  name, id, placeholder or label looks like a card number, CVC or expiry, and
  every iframe of another origin (whole box). `otp`: `autocomplete=one-time-code`
  and fields named like otp, totp, code, 2fa, mfa. `inputs`: every text field,
  text area and editable area that has content. `secrets`: fields and text that
  contain one of `params.secrets` (only strings of 4 to 1024 characters). `emails`:
  text and field values that look like an email address.
* Matching text is covered by the box of its text node, so a text node that
  shares a line with other words is masked as a whole.
* Boxes sit in a closed shadow root, on top of everything including modal
  dialogs, and are drawn in every frame the extension can script, each in its own
  frame. Open shadow roots are searched.
* Fails closed: an unknown category, a page the extension cannot script (browser
  pages, Firefox without site access) or a frame it could not reach gives the error
  `Could not censor this page; no screenshot taken.` and no image.
* The reply is the usual screenshot plus `censored: true` and `masked`, the number
  of boxes. Secrets never appear in replies, errors or the connection history.

Limits: text drawn on a canvas or in an image, closed shadow roots, text split
over several elements (a secret broken by markup), content that moves between
the boxes being drawn and the capture, and secrets that differ in case or
spacing are not found. Fields in other origins' frames are only found where
the extension may script that frame; the frame's box is masked for `cards` only.

API: `POST /api/extension/pair`, `GET /api/extension/nodes`,
`DELETE /api/extension/nodes/<browser>`, and
`POST /api/extension/nodes/<browser>/command {tab, action, params}`.
The existing peer proxy forwards listing, commands and revocation, but **never
pairing**. Pair directly with the hosting daemon using the dashboard or its cluster credential.

## Security boundary

- Pairing needs the CLI secret or a valid dashboard cookie with a same-origin
  HTTPS browser fetch. Bare viewer bearer tokens are refused. The extension receives
  only an origin-bound single-use code, sent in its first WebSocket message,
  never a URL, cookie, or cluster-wide credential. The daemon stores a digest of
  unused codes. Host validation and existing origin protections remain intact;
  only the exact extension connection endpoint admits an extension origin.
- Temporary browsers are untrusted registrations, not cluster peers. They cannot
  spawn sessions, receive peer requests, or obtain other nodes' credentials.
- The daemon and extension both enforce shared-tab membership and separate
  control grants. The native host has its own grant table. The popup verifies
  that the selected tab still has the URL it displayed before approving it.
- Viewing allows fixed screenshot/text operations, never caller-provided script
  or input. Control includes the shared page's signed-in authority and its data.
  It is appropriate only for daemon clients you trust with those accounts.
  Arbitrary content evaluation can act with that site's authority, including
  requests and same-origin windows reachable by the page.
- Browser-wide CDP domains, target attachment, cookie/storage APIs,
  file-system upload commands, and persistent injected scripts are blocked, in
  the daemon and again in the extension. Browser chrome,
  private windows, unshared tabs, desktop control, native file pickers and
  browser permission dialogs are outside the grant. Native automation is
  currently Linux-only. Controlling Chromium automation clients can change
  tab emulation; the extension resets supported overrides when they disconnect.
- Limits: 32 extension sockets (including pending handshakes), 128 shared tabs,
  bounded command queues, a five-second authentication deadline, heartbeat
  liveness checks, and an eight-MiB response limit. Registrations and grants are
  memory-only; remembered identities and key digests persist. Sensitive responses have `Cache-Control: no-store`.
- The extension has no externally-connectable interface,
  remote-loaded code, analytics, or background tab discovery sent to a server.
  Server URL, display name and preferences are saved persistently; a browser key
  is stored only when you explicitly choose to remember the browser. Screenshots and commands
  are not recorded by this feature. Agent tool arguments/results may be logged:
  do not type credentials through these tools.

Chromium automation uses an explicit method allowlist. Playwright can create
an isolated utility world with an empty initialization script; executable
initialization scripts and reload-time scripts are refused. This means
`addInitScript` is unavailable on shared browsers. Runtime evaluation in the
currently shared page remains available under a control grant. Loopback IP
spellings, localhost subdomains and trailing-dot daemon names are excluded;
these URL checks do not resolve arbitrary DNS aliases to local addresses.

## CI and releases

CI builds both ZIPs, lints the Firefox manifest/source, checks JavaScript and
Python permission/framing boundaries, runs Rust format/Clippy/tests and Nix
checks, then exercises real isolated Chromium and Firefox browsers on a scratch
runner. The Firefox round-trip fixture pregrants native messaging and injects a
test-only popup driver; production background and companion code are unchanged.

On a matching `v<Cargo.toml version>` tag, signing waits for all those checks on
that source. Configure repository secrets `BROWSER_NODE_AMO_API_KEY`,
`BROWSER_NODE_AMO_API_SECRET`, and `BROWSER_NODE_CHROMIUM_SIGNING_KEY` before using
it. The Chromium key must remain stable. The signed packages are not in git: they are
release assets, and `browser/packages/metadata.json` pins their version and SHA-256
for the Nix package (which fetches them) and for CI, which checks them against the
pinned tag's source. After signing, the workflow commits the new pin to `main`.
The workflow reuses the tag's release assets when they match the source; otherwise it signs Firefox unlisted
through AMO and creates a CRX3 with Chrome. It compares payloads to the source,
produces checksums and provenance, preserves the artifacts, and uploads them to
the tag's release (creating a draft if absent). No signing credentials are
needed for development or normal CI. AMO signs a version only once: bump the
shared version for extension releases and reuse completed signing artifacts
when retrying a later failed step.

Development checks: `just browser-build`, `just browser-check`. Run
`just browser-smoke` with the debug daemon binary, Node 22+, Chromium, and
Firefox on PATH, on a scratch host. Smoke checks use no real browser profiles,
accounts, or infrastructure credentials.

Browser API references: [Chrome optional permission constraints](https://developer.chrome.com/docs/extensions/reference/api/permissions),
[Firefox screenshot permissions](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/tabs/captureTab),
[Mozilla remote protocol security](https://firefox-source-docs.mozilla.org/remote/Security.html).

## Nix installation

The flake exports `firefox-addon`, `chromium-addon` (with `extensionId`), and
`browser-native-host`. Install the signed Firefox XPI through
`programs.firefox.policies.ExtensionSettings` with a `file://` install URL; add
the native host to Home Manager's `programs.firefox.nativeMessagingHosts`.
For managed profiles, use `installation_mode = "force_installed"`. The Firefox
manifest declares the node's native messaging, history, bookmark, and file
transfer API permissions as required; the popup's feature switches still
control when those APIs are used. Firefox keeps **Access local files on your
computer** as a separate user-controlled permission, so enable it in Add-ons
Manager if a workflow needs `file://` access.
Chromium supports the CRX through `programs.chromium.extensions` with its ID,
`crxPath` and package version, as in the rbw fork. Signing keys stay in the
vault and GitHub repository secrets, outside Nix and the source tree.

For trusted Firefox control, fully exit Firefox, then launch it with
`MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1 firefox --remote-debugging-port 9222` using
the same profile. Launching against an already-running ordinary Firefox reuses
that process and does not enable the Remote Agent. The `firefox-browser-node`
launcher supplies these flags, but it also reuses an already-running Firefox;
fully quit Firefox before using it. Pairing connects the companion but does not
share any tabs: explicitly select tabs and whether to allow control.

## Public links for extension sessions

Enable **Allow public links** in the owner’s extension, then choose **Share…** in
its handoff menu or dashboard session card. Links can watch the shared tab and
hear its media audio unless **Share sound** is disabled. A controlling link can
navigate, switch between all shared tabs, open tabs when allowed, close tabs,
and send page input, within the owner’s per-tab control grants. Unshared,
private and restricted browser pages remain outside the session.

Disabling public links or reconnecting the extension invalidates existing public
links. Re-enabling requires a new link; old tokens never regain access. Public
links do not expose the vault, raw CDP, or authenticated file transfer methods.

The public viewer supports Ctrl+plus/minus, Ctrl+wheel, and Ctrl+0 for local
zoom/reset. Drag to pan a magnified view-only picture. Handoff views support the
same desktop gestures. The overflow menu scrolls within small windows; picture
quality has a separate Auto switch and a manual 15–100 slider.
