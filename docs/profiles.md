# Profiles, proxies and notes

Optional persistent profiles via `?profile=<name or id>` query parameter, alongside ephemeral auto-cleaned sessions. Each profile lives in `/var/lib/browser-daemon/profiles/<uuid>/` with a `profile.json` holding its free-text name (e.g. `Google (p@example.com)`) and engine; the API reports the directory as `storage_dir`. Name-based directories from older versions are migrated on startup.

## What a profile keeps

cookies (including the ones without an expiry that many logins use), localStorage and IndexedDB, like a desktop browser. A session of a profile is quit properly when it stops, so the browser writes its data first (a signal would lose cookies set in the last seconds), and the profile's saved tabs are not restored: only the pages in its default tabs open. This holds for sessions made by agents through Playwright too: Playwright works in a context of its own, which the daemon maps onto the profile's. Throwaway sessions keep nothing, until **Save as profile** (session menu in the dashboard and handoff, `browser-daemon session save-as-profile`, `POST /api/sessions/<id>/save-as-profile {"name": "..."}`): the browser quits, its data is copied into a new profile, and a session of that profile opens the same pages.

## Moving profiles between nodes

Discovers peer nodes across Tailscale/wireguard meshes and transfers persistent browser profiles between nodes with live progress toasts.

### Automatic placement and node labels

A node's labels are what placement can target. Give a node labels with repeated
`--node-group` arguments (or NixOS `services.browser-daemon.nodeGroups = [ "cloud" ];`),
or in its settings on the dashboard's Nodes tab, Settings → Labels, `browser-daemon label add node NAME cloud`, or
`PATCH /api/settings` with `{"labels": [...]}` (`groups` is the old name). Labels from
the startup flags are locked: change them in the flags or Nix option. They appear in
the mesh inventory and MCP `browser_status`. Nodes without labels remain usable when
no label is requested.

MCP `browser_use` accepts `profile`, `node` and `label` (`group` is the old name). Requesting a saved
profile on another node moves it there before opening it. A label restricts
placement to the nodes that carry it; an explicit node must carry it too.
An active profile stays on its node. Otherwise a label request selects the
least-utilized online node with capacity and the required browser engine. For
requests without a label, a matching resident profile is preferred.

The authenticated `POST /api/mesh/placement` endpoint accepts:

```json
{"profile": "work", "group": "cloud", "engine": "chromium"}   // "group" names a node label
```

It returns `node`, `node_url` and `profile`. Call the selected node's session
or run API afterwards. Placement does not reserve capacity or start a browser.
`create: true` allows a missing profile for a subsequent session or run to
create; it does not create or reserve that profile itself. Clients creating a
new profile concurrently must coordinate its name and destination.

An active profile can stay on a matching node, but cannot be moved. Transfers
never overwrite a destination profile. Duplicate names, incomplete profile
inventory and a group without available capacity cause an error rather than
fallback; one profile that several nodes own after a replication conflict is
not a duplicate (see below). A node that is down stops only what it may hold. Each
node remembers the profiles its peers had when they last answered: a profile
that a down node had is an error until it is back, as creating it would lose its
logins to a new, empty copy. Any other profile is found or created as usual. A
failed request can leave complete copies on both nodes; resolve
those copies before retrying. If opening a session fails after a successful
move, the profile stays on its destination.

The CLI and dashboard's explicit transfer controls remain available; group
placement is exposed through the API, MCP and Python client.

### Replication within a pool

A profile can name a **pool**: a node label whose nodes keep a replica of it
(`browser-daemon profile set NAME --pool cloud`, `PATCH /api/profiles/<name>`
with `{"pool": "cloud"}`; `none` stops it and removes the replicas). One node
**owns** the profile: its copy is the one sessions use and the only one any
listing shows. Every other node of the pool (ephemeral nodes never) keeps a
replica in `<profiles>/.replicas/<id>/`.

- **When it syncs.** Whenever the profile is free: right after a session of it
  ends (the browser has quit and written its data), and every five minutes for
  nodes that were away and for changes without a session (a rename, notes).
  A session that starts while its profile syncs does not wait: the sync stops,
  the replica keeps what it had (an upload cut short is never swapped in), and
  the sync runs again when the session ends.
- **What it sends.** Only files whose size or modification time differ from the
  replica's, and never what a browser rebuilds by itself: caches (`Cache`,
  `Code Cache`, `GPUCache`, shader caches, Service Worker caches, Firefox's
  `cache2` and `startupCache`) and lock files. A replica is updated in a copy
  and swapped in whole, so it is never half new.
- **Generation.** A profile counts the sessions that ended on it
  (`generation`, in the API and `profile.json`): the copy with the highest
  count is the newest.
- **Opening it elsewhere.** When placement chooses another node of the pool, the
  owner hands the profile off: a last sync (usually small), then its copy
  becomes a replica and the target's replica becomes the profile. An active
  profile stays where it is. A session started directly on a node that holds a
  replica (`?profile=NAME`, without placement) does the same instead of
  creating an empty profile of that name; it is refused when the owner does not
  answer and another node has a newer replica.
- **Status.** The owner reports each replica's generation, when it last checked
  it and why a sync failed (`replication` in the profile API). The dashboard
  shows it as a chip on the profile (`cloud · 3/3 current`, `syncing…`),
  details on hover, and sets the pool under **Replication** in the profile's
  sheet. The status lives in the owner's memory; after a restart the first
  round (a minute in) fills it again.
- **The owner is unreachable.** Placement promotes the newest replica among the
  nodes that answer, instead of failing. What a session on the lost owner wrote
  after its last sync is lost. When that node is back, two nodes own the
  profile; within five minutes the losing copy is backed up (backup label
  `replication conflict`) and steps down to a replica. A copy a browser runs on
  wins over an idle one, whatever their generations: it holds what its session
  writes, and a persistent session never ends to let it step down. Its
  generation is raised above the other copy's, so that copy, now a replica
  with its own files, shows as behind until a sync replaces it. Otherwise the older copy loses (lower
  generation, then the earlier promotion). When both copies run a browser,
  neither steps down until its session ends. Until the conflict is settled,
  placement uses the winning copy and keeps the browser on its node.

Replicas put the profile's logins on every node of the pool: give a pool only
to profiles that should be there.

## Ephemeral nodes

Configure both `--ephemeral-up` and `--ephemeral-down` (NixOS:
`services.browser-daemon.ephemeralUp` and `ephemeralDown`) with executable
paths. The daemon passes a unique lease ID as the only argument to either
executable. The up command must provision a node running a compatible daemon,
wait until it accepts requests, and print a JSON object containing its base
URL, for example `{"url":"https://worker.example.org"}`. The node must
accept the coordinator's cluster secret and be reachable by the client.
The down command must destroy the resource associated with the lease ID and
be idempotent, including when provisioning failed before creating anything.
The provider must retain the lease-to-resource mapping across restarts and
coordinate concurrent up/down calls. Use a provider-side maximum lifetime as
a backstop for failures outside the daemon's control.
When a lifetime is requested, the up command also receives
`BROWSER_DAEMON_EPHEMERAL_TTL_SECONDS` as a decimal number of seconds. Providers
can use it to set their own maximum lifetime.

A node with a session but without a lifetime is destroyed after it gave no
answer for an hour. Time during which the coordinator itself has no network does
not count, and the hour starts over when the coordinator restarts.

While it runs, the up command can say what it is doing: the daemon keeps the
last line it writes to stderr (colour codes and control characters removed,
at most 120 characters) as `progress` of the node, which is `starting` until
the command is done. The dashboard shows it while a session on a new ephemeral
node is launched.

To provision a node ahead of a session, choose **Add a node → Ephemeral** in
the dashboard, or call `POST /api/ephemeral/nodes` with optional `ttl_seconds`
and `lease_id` (an id of your own choosing, to follow the node in the node list
while it starts).
The default is two hours; the API accepts 60 seconds through 24 hours. The
node remains available until its lifetime expires or its single session ends.
The lifetime is a maximum even while a session is active. Ready nodes appear in
the Nodes view, where a session can be started or the node removed. The API
equivalents are `POST /api/ephemeral/<lease_id>/sessions` and
`DELETE /api/ephemeral/<lease_id>`.

Call authenticated `POST /api/ephemeral/sessions` with the usual session
creation options, `browser-daemon session new --ephemeral-node`, or MCP
`browser_use` with `{"ephemeral":true}`. In the dashboard, choose **New session**
and pick **Ephemeral node** under Options › Node. The live view keeps this node alive;
closing the last live view or automation client starts the disconnect grace period.
The dashboard reaches the worker through its provider, without exposing the
cluster secret to the browser. The
response contains `node_url` and `session`; connect to the node's `/chromium`
or `/firefox` with `session_id` set to that session's ID. The session is always
non-persistent. Saved profiles and node/group selectors are not supported for
ephemeral nodes. A session that has never had a client expires after two
minutes. After the last automation client disconnects, a five-second window
allows reconnection; then the session closes and the coordinator runs the down
command. Failed teardown is retried and leases are recovered after coordinator
restart. A node that is unreachable cannot be confirmed closed, so the
coordinator keeps retrying; the provider's maximum lifetime is the backstop.
Active and starting workers appear in the dashboard's **Nodes** view and in
`browser-daemon node list`. The dashboard can open their live view or stop their
session, which also decommissions the worker.
Requests sent to another mesh node are forwarded to an online provider; nodes
advertise the capability as `ephemeral_provider` in mesh inventory.

The commands run as the daemon's service user under its systemd restrictions.
An rworker adapter can use a dedicated `rworker-browser-daemon` image; see the rworker
profile configuration for its startup and controller access. Start a disposable
node with `--ephemeral-node`: it allows one session over its lifetime and forces
that session to be non-persistent, even if a caller requests persistence.

### What an ephemeral node serves

A node started with `--ephemeral-node` is for one session and runs untrusted pages, so it
serves its browser and that session and nothing else. It has no web UI (the
dashboard, the live view's page, share pages, the extension page: the
coordinator serves those and relays the live view), ignores `--peer`, and
answers 404 on the mesh's routes (`/api/peers`, the mesh overview and
placement, `/api/ephemeral`, `/api/run`, profiles, the secret agent's routes,
shared browsers). Its sessions have no vault access unless the node's `vault`
setting is switched on (see [rbw](rbw.md)). Its settings and labels are
read-only over the API (`PATCH /api/settings` answers 404), so the node cannot
promote itself, for example to vault access: set them in the node's settings file
where it is provisioned.

An ephemeral node never gets the cluster secret. The coordinator derives a
secret for each node from the cluster secret and the node's id and hands it to the
up command in `BROWSER_DAEMON_EPHEMERAL_SECRET`; the up command must install it as
the node's cluster secret (`--cluster-secret-file`). The coordinator uses it for
everything it sends to that node, and the create responses carry it as
`node_secret` (a caller with a viewer token gets a `node_token` of the node
instead), which the MCP server, the Python client and the CLI present to that
node. Such a secret, and a token made from it, work on that one node and nowhere
else, so a browser exploit that reaches the node's files or the requests it
receives gets nothing that works on the mesh or on another node.

## Upstream proxies

Route a session through a SOCKS or HTTP proxy configured on its node (`services.browser-daemon.proxies`). Pick one per session (`"proxy": "<id>"` when creating it, `?proxy=<id>` on `/chromium` and `/firefox`, `none` for direct) or store a default on a profile (`PATCH /api/profiles/<name> {"proxy": "<id>"}`). A running session switches on the fly (`POST /api/sessions/<id>/proxy {"proxy": "<id>"}`, the session menu in the dashboard and handoff, `p` in the TUI): browsers always talk to a per-session SOCKS5 relay in the daemon, which forwards directly or through the chosen proxy and drops open connections when the route changes. DNS goes through SOCKS5 proxies, and WebRTC is kept from bypassing them. `GET /api/proxies` lists a node's proxies. A proxy URL may carry a login (`socks5://user:password@host:1080`, percent-encoded; HTTP proxies get Basic; keep it in a file with `url_file` instead of `url`); the API never shows it. A node can be such a proxy for the others, and they pick it up by themselves as `node:<name>`: see [SOCKS5 egress](nixos.md#socks5-egress).

## Labels

Labels are short tags (`ha`, `work`) that group **nodes, profiles, sessions and recordings**, and that the dashboard's tabs filter by (the **Labels** button next to the tabs; an item must carry every selected label). A label is 1 to 32 characters (letters, digits and `- _ . : /`, stored in lowercase); an item carries up to 16.

- **Where they live.** A node's in its settings (plus the locked ones from `--node-group`), a profile's in its metadata (they move, back up and export with it), a recording's in its directory, a session's beside its state until it ends. A session of a profile starts with the profile's labels (a copy), and `POST /api/sessions` takes `labels` on top.
- **Putting them on things.** The **Labels…** entry of an item's menu (the Nodes tab's settings for a node); `browser-daemon label add|remove node|profile|session|recording TARGET LABEL...`; `profile new|set --label` (also `--add-label`, `--remove-label`, `--clear-labels`; `profile ls --label ha`); `PUT /api/item-labels/<kind>/<id>` with `labels` (replace), `add`, `remove`; `labels` on `POST|PATCH /api/profiles`. Overview, `GET /api/profiles` and `browser_status` carry them as `labels`.
- **Settings → Labels** lists every label with what carries it, and edits them: rename (on every node, profile, session and recording), delete (the label comes off all of them: a node whose startup flags set it keeps it), and give each an **icon** and a **color**. An icon is a [Material Design Icons](https://pictogrammers.com/library/mdi/) icon (`mdi:home-assistant`), a [Simple Icons](https://simpleicons.org) brand logo (`simple-icons:homeassistant`) or an image of your own (png, svg, webp, jpeg or gif, up to 128 KB); the picker searches both sets, which the daemon serves from `/assets/iconsets/` (licenses in `assets/iconsets/LICENSES.md`). A color is `#rrggbb`; it tints the label wherever it is shown. The same from the shell: `browser-daemon label ls|set|rm`, `label set NAME --icon mdi:home-assistant | --icon simple-icons:homeassistant | --icon-file FILE | --clear-icon`, `--color "#18bcf2" | --clear-color`, `--rename NEW`; `PUT|DELETE /api/labels/<name>` (`icon`, `color`, `rename_to`).
- **One registry per mesh.** Icons, colors and deletions are kept by every node. An edit is pushed to the peers that are up, and nodes compare registries whenever the mesh overview is fetched, so a node that was away catches up (the newest change wins; a delete or rename leaves a tombstone for 30 days, which takes the label off, or replaces it on, that node's items). A label exists as soon as an item carries it: the registry only holds its icon and color.

## Notes

sessions, profiles and recordings take notes (short texts with their time, in Markdown: emphasis, code, links, lists and task boxes, quotes; rendered without HTML, links only to http(s) and mailto): the dashboard's menus (**Notes…**) and the note badges on cards and rows, the live view's session menu, `browser-daemon session|profile|recording note TARGET [TEXT|-]` (without TEXT: list), `GET|POST /api/notes/<sessions|profiles|recordings>/<id>`, `PUT|DELETE /api/notes/<kind>/<id>/<note>`. A profile's notes live in its directory (`bd-notes.json`: they move, back up and export with it, and clearing its data keeps them), a recording's in its directory, a session's in the state directory until the session ends. The overview carries each item's count and latest note, and the search fields find notes.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../dashboard-profiles-dark.png">
  <img src="../dashboard-profiles.png" alt="Profiles with free-text names and per-profile proxies">
</picture>
