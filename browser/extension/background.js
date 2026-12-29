/* Local extension code only; dashboard bridge requires explicit daemon approval. */
if (typeof importScripts === 'function') importScripts('policy.js', 'proxy.js', 'audio.js', 'files-page.js', 'files.js', 'favicon.js', 'censor.js', 'tab-content.js', 'local-api.js', 'signals.js');
const api = globalThis.browser || chrome;
const chromium = typeof api.runtime.getBrowserInfo !== 'function';
// Firefox for Android has no history or bookmarks, and asking for those permissions
// throws a type error (which made the popup fail to load).
const android = typeof navigator !== 'undefined' && /Android/.test(navigator.userAgent || '');
async function hasHistoryAccess() {
  if (android) return false;
  try { return await api.permissions.contains({permissions: ['history', 'bookmarks']}); } catch { return false; }
}
void api.storage.local.setAccessLevel?.({accessLevel: 'TRUSTED_CONTEXTS'});
let socket = null;
let registration = null;
let clientConnected = false;
let shared = new Map();
const attached = new Set();
const attaching = new Map();
// Live views (daemon relay channels) per tab, and Firefox's emulated screencasts.
const channels = new Map();
const casts = new Map();
// Chromium screencasts, per tab: frames are acknowledged here at once, so the
// browser never waits for a viewer's round trip; viewers get at most
// CAST_WINDOW in flight (enough for ~50 fps at 80 ms) and, while they are
// behind, only the newest frame.
const CAST_WINDOW = 4;
const screencasts = new Map();
function castState(tab) {
  if (!screencasts.has(tab)) screencasts.set(tab, {inflight: 0, pending: null});
  return screencasts.get(tab);
}
// Every viewer of a tab shares its one debugger session, so its one screencast:
// tab -> channel -> what that viewer asked for. It ends with the last of them.
const castViewers = new Map();
async function startScreencast(tab, channel, params) {
  const viewers = castViewers.get(tab) || new Map();
  castViewers.set(tab, viewers);
  // One that runs (or that a reload left "active" without frames) must end first.
  if (viewers.size) void cdp(tab, 'Page.stopScreencast', {}).catch(() => {});
  viewers.set(channel, params);
  screencasts.delete(tab);
  // Large enough for each of them; no bound when one asked for none.
  const merged = {...params};
  for (const name of ['maxWidth', 'maxHeight', 'quality']) {
    const values = [...viewers.values()].map(p => p[name]);
    if (values.every(Number.isFinite)) merged[name] = Math.max(...values); else delete merged[name];
  }
  try { return await cdp(tab, 'Page.startScreencast', merged); }
  catch (error) { if (viewers.get(channel) === params) viewers.delete(channel); throw error; }
}
// Whether someone else still watches, so the screencast has to go on.
function leaveScreencast(tab, channel) {
  const viewers = castViewers.get(tab);
  viewers?.delete(channel);
  const cast = screencasts.get(tab);
  if (!viewers?.size) { castViewers.delete(tab); screencasts.delete(tab); return false; }
  // Frames the leaving viewer did not acknowledge no longer count.
  if (cast) {
    cast.inflight = 0;
    if (cast.pending) { const frame = cast.pending; cast.pending = null; cast.inflight++; sendEvent(tab, 'Page.screencastFrame', frame); }
  }
  return true;
}
// By default every tab is shared (all: true), with the remote control choice.
// Without that, chosen tabs are, and new ones join if autoShare.
// follow: the tab a live view switches to comes to the front here as well.
// agentGroup/agentIdle: where tabs a client opened go, and when they close by themselves (minutes, 0 = never).
let sharing = {all: true, autoShare: true, control: false, follow: false, audio: true, files: false, public: false, agentGroup: true, agentIdle: 10};
const AGENT_IDLE_CHOICES = [10, 30, 60, 0];
let publicGrant = crypto.randomUUID();
const sharingReady = api.storage.local.get(['shareAll', 'autoShare', 'shareControl', 'followView', 'shareAudio', 'shareFiles', 'sharePublic', 'agentGroup', 'agentIdle']).then(async saved => {
  sharing = {all: saved.shareAll !== false, autoShare: saved.autoShare !== false, control: saved.shareControl === true, follow: saved.followView === true, audio: saved.shareAudio !== false, files: saved.shareFiles === true, public: saved.sharePublic === true,
    agentGroup: saved.agentGroup !== false, agentIdle: AGENT_IDLE_CHOICES.includes(saved.agentIdle) ? saved.agentIdle : 10};
  if (sharing.files && !(await api.permissions.contains({origins: chromium ? ['http://*/*', 'https://*/*'] : ['<all_urls>'],
      ...(!chromium ? {permissions: ['webRequest', 'webRequestBlocking', 'webRequestFilterResponse']} : {})}))) {
    sharing.files = false;
    await api.storage.local.set({shareFiles: false});
  }
});
// Controllers may open tabs where those are shared with control.
const canOpen = () => sharing.control && (sharing.all || sharing.autoShare);
async function shareEverything() {
  if (!registration || !sharing.all) return;
  for (const tab of await api.tabs.query({})) {
    if (!tab.incognito && !shared.has(tab.id)) shared.set(tab.id, {origin: null, control: sharing.control, paused: true});
  }
  if (!chromium) for (const [id, grant] of shared) if (grant.control && !grant.paused) void hookPasskeys(id).catch(() => hooked.delete(id));
  publishSoon();
}
async function openTab({url, tab_group: group, container, agent, activate}, windowId) {
  if (url !== 'about:blank' && !safeURL(url)) throw new ShimError('Local services and daemon pages cannot be opened remotely.');
  const cookieStoreId = await containerStore(container);
  // Place the tab first, so a failed group operation leaves focus alone.
  const created = await api.tabs.create({url, active: false, ...(windowId ? {windowId} : {}), ...(cookieStoreId ? {cookieStoreId} : {})});
  await applyNamedTabGroup(created, group);
  shared.set(created.id, {origin: null, control: true, paused: true});
  if (agent === true) await claimAgentTab(created.id);
  if (activate === true && agent !== true) {
    await api.tabs.update(created.id, {active: true});
    if (api.windows && created.windowId !== undefined) {
      await api.windows.update(created.windowId, {focused: true});
    }
  }
  publishSoon();
  return {tab: created.id};
}
// Tabs opened by MCP and their popups belong to the agent: they go into one collapsed "Agents" group per window and
// close by themselves once nobody has touched them for a while. They are kept in
// storage.session (the worker sleeps) as tab id -> {touch: ms, group: id}.
// A tab the owner moves out of the group, unshares or takes over stops being one.
const AGENT_GROUP_TITLE = 'Agents';
const agentTabs = new Map();
const agentReady = api.storage.session.get('agentTabs').then(({agentTabs: saved}) => {
  for (const [id, entry] of Object.entries(saved || {})) if (!agentTabs.has(Number(id))) agentTabs.set(Number(id), entry);
}).catch(() => {});
const saveAgentTabs = () => api.storage.session.set({agentTabs: Object.fromEntries(agentTabs)}).catch(() => {});
// Client commands running now: {tab, id, connection, cancelled}.
const runs = new Set();
function touchAgentTab(id) {
  const entry = agentTabs.get(id);
  if (!entry) return;
  entry.touch = Date.now();
  void saveAgentTabs();
}
async function claimAgentTab(id) {
  await agentReady;
  agentTabs.set(id, {touch: Date.now(), group: null});
  void saveAgentTabs();
  groupAgentTab(id);
}
async function claimOpenedTab(tab) {
  await agentReady;
  // The creation event can come before the opener is known.
  const opener = tab.openerTabId ?? (await api.tabs.get(tab.id).catch(() => null))?.openerTabId;
  if (opener !== undefined && agentTabs.has(opener)) await claimAgentTab(tab.id);
}
function releaseAgentTab(id, ungroup = false) {
  const entry = agentTabs.get(id);
  if (!entry) return;
  agentTabs.delete(id);
  void saveAgentTabs();
  if (ungroup && entry.group !== null && api.tabs.ungroup) void Promise.resolve(api.tabs.ungroup(id)).catch(() => {});
}
// The owner dragged a tab out of the group (or ungrouped it): it is theirs now.
function agentGroupChanged(id, groupId) {
  const entry = agentTabs.get(id);
  if (entry && entry.group !== null && entry.group !== groupId) releaseAgentTab(id);
}
// Tab groups: Chromium 89+ and Firefox 139+ (the manifest needs 142). Where the
// API is missing (Firefox for Android) tabs stay ungrouped, and still close when idle.
const groupsSupported = () => !!(api.tabs.group && api.tabGroups);
async function applyNamedTabGroup(tab, name) {
  if (name == null) return;
  const placement = groupChain.then(() => placeInNamedTabGroup(tab, name));
  groupChain = placement.catch(() => {});
  return placement;
}
async function placeInNamedTabGroup(tab, name) {
  try {
    if (!groupsSupported()) throw new Error('This browser does not support tab groups.');
    if (typeof name !== 'string' || !name.trim() || name.trim().toLowerCase() === 'agents') {
      throw new Error('Invalid or reserved tab group name.');
    }
    const groups = await api.tabGroups.query({windowId: tab.windowId});
    const group = groups.find(candidate => candidate.title === name);
    if (group) {
      await api.tabs.group({tabIds: [tab.id], groupId: group.id});
    } else {
      const id = await api.tabs.group({tabIds: [tab.id]});
      await api.tabGroups.update(id, {title: name});
    }
  } catch (error) {
    await api.tabs.remove(tab.id).catch(() => {});
    throw error;
  }
}
globalThis.applyNamedTabGroup = applyNamedTabGroup;
// Firefox containers (contextual identities): a name (exact, else case-insensitive)
// or a cookieStoreId such as `firefox-container-3`. Chromium has no containers.
async function containerStore(container) {
  if (container == null) return null;
  if (typeof container !== 'string' || !container.trim() || container.length > 256) throw new ShimError('Invalid container name.');
  if (!api.contextualIdentities) throw new ShimError('This browser has no containers (Firefox only).');
  let identities;
  try {
    identities = await api.contextualIdentities.query({});
  } catch {
    throw new ShimError('Containers are turned off in this browser (privacy.userContext.enabled).');
  }
  const wanted = container.trim();
  const exact = identities.find(c => c.cookieStoreId === wanted) || identities.find(c => c.name === wanted);
  const folded = identities.filter(c => c.name.toLowerCase() === wanted.toLowerCase());
  const found = exact || (folded.length === 1 ? folded[0] : null);
  if (!found) {
    const names = identities.map(c => c.name).join(', ');
    throw new ShimError(`No container named "${wanted}"${names ? ` (available: ${names})` : ' (this browser has none)'}.`);
  }
  return found.cookieStoreId;
}
globalThis.containerStore = containerStore;
let groupChain = Promise.resolve();
function groupAgentTab(id) {
  if (!sharing.agentGroup || !groupsSupported()) return;
  groupChain = groupChain.then(() => placeInAgentGroup(id)).catch(() => {});
}
async function placeInAgentGroup(id) {
  await Promise.all([agentReady, sharingReady]);
  const entry = agentTabs.get(id);
  if (!entry || !sharing.agentGroup) return;
  const tab = await api.tabs.get(id);
  const [ours] = await api.tabGroups.query({windowId: tab.windowId, title: AGENT_GROUP_TITLE});
  if (typeof tab.groupId === 'number' && tab.groupId !== -1) {
    // A popup joins its opener's group on its own; any other group is the owner's.
    if (ours && tab.groupId === ours.id) { entry.group = ours.id; void saveAgentTabs(); }
    return;
  }
  const group = await api.tabs.group({tabIds: [id], ...(ours ? {groupId: ours.id} : {})});
  if (!ours) {
    // Collapsed (unless the tab is in front: that would pull it away), at the start of the strip, after pinned tabs.
    await api.tabGroups.update(group, {title: AGENT_GROUP_TITLE, color: 'purple', collapsed: !tab.active});
    const pinned = (await api.tabs.query({windowId: tab.windowId, pinned: true})).length;
    await api.tabGroups.move(group, {index: pinned}).catch(() => {});
  }
  if (agentTabs.get(id) === entry) { entry.group = group; void saveAgentTabs(); }
}
const tabInUse = id => [...runs].some(run => run.tab === id) || [...channels.values()].includes(id) || mediaAudio.has(id);
async function sweepAgentTabs() {
  await Promise.all([agentReady, sharingReady]);
  const open = new Map((await api.tabs.query({})).map(tab => [tab.id, tab]));
  const now = Date.now();
  const {agentSweepAt} = await api.storage.session.get('agentSweepAt');
  await api.storage.session.set({agentSweepAt: now});
  // After a suspend the clock jumped: the idle time was the machine's, not the agent's.
  const resumed = typeof agentSweepAt === 'number' && now - agentSweepAt > 5 * 60000;
  const limit = sharing.agentIdle * 60000;
  for (const [id, entry] of [...agentTabs]) {
    const tab = open.get(id);
    if (!tab) { agentTabs.delete(id); continue; }
    // In front, running a command or watched (live view, recording, sound): in use.
    if (resumed || tab.active || tabInUse(id)) entry.touch = now;
    else if (limit && now - entry.touch >= limit) { agentTabs.delete(id); await Promise.resolve(api.tabs.remove(id)).catch(() => {}); }
  }
  await saveAgentTabs();
}
// Taking a tab back (or closing it) ends the commands still running on it: the
// daemon is told at once, and what the command does next finds no grant.
function cancelTabCommands(tab) {
  for (const run of runs) {
    if (run.tab !== tab || run.cancelled) continue;
    run.cancelled = true;
    if (socket === run.connection && run.connection.readyState === WebSocket.OPEN) run.connection.send(JSON.stringify({type: 'result', id: run.id, error: 'Sharing ended.'}));
  }
}
function tabTakenBack(id) {
  cancelTabCommands(id);
  releaseAgentTab(id, true);
}
// One tab, on or off, for the menu, the shortcut and the popup.
async function setTabShared(tab, on) {
  if (!registration) throw new Error('Connect this browser first.');
  if (on) {
    if (!safeTab(tab)) throw new Error('This tab cannot be shared.');
    if (!shared.has(tab.id)) shared.set(tab.id, {origin: new URL(tab.url).origin, control: sharing.control, paused: false});
    if (chromium) void attach(tab.id).catch(() => {});
    else void hookPasskeys(tab.id).catch(() => hooked.delete(tab.id));
  } else {
    shared.delete(tab.id);
    tabTakenBack(tab.id);
    await detach(tab.id);
  }
  await publish();
}
async function toggleTab(tab) {
  try {
    tab ||= (await api.tabs.query({active: true, lastFocusedWindow: true}))[0];
    if (!tab) return;
    await setTabShared(tab, !shared.has(tab.id));
  } catch (error) { record(`Share toggle failed: ${error.message}`); }
}
// Every allowed daemon origin, so no shared tab can ever show a daemon page.
let daemons = new Set();
let policyCache = null;
let discoveryCache = null;
let heartbeat = null;
let expiryTimer = null;
let lastAnswer = 0;
let restoring = false;
let status = 'Disconnected';
// Set when the last disconnect was a failure rather than the user's choice.
let failed = false;
let generation = 0;
let busy = 0;
let tabSerial = Promise.resolve();
let nativePort = null;
let nativeReady = false;
let nativeConnecting = null;
let pendingConnection = null;
let pendingTimer = null;
let history = [];
let historyWrites = Promise.resolve();
const historyReady = api.storage.session.get('connectionHistory').then(saved => {
  history = Array.isArray(saved.connectionHistory) ? saved.connectionHistory.slice(-12) : [];
  if (history.at(-1)?.message === 'Connected') status = 'Background restarted — pair again to reconnect';
});
function record(message) {
  history.push({at: Date.now(), message});
  history = history.slice(-12);
  historyWrites = historyWrites.then(() => api.storage.session.set({connectionHistory: history})).catch(() => {});
}
function permissionPattern(server) {
  const u = new URL(server);
  return `${u.protocol}//${u.hostname}/*`;
}
async function connectPrepared() {
  if (!pendingConnection) return;
  const candidate = pendingConnection;
  if (!(await api.permissions.contains({origins: [permissionPattern(candidate.server)]}))) return;
  if (pendingConnection !== candidate) return;
  pendingConnection = null;
  clearTimeout(pendingTimer);
  try { await connect(candidate); }
  catch { await stop('Connection could not start — check the daemon URL and permissions'); }
}
const nativePending = new Map();

let lastDashboardRequest = 0;
// Allowed daemons whose site access was granted: their dashboards can pair.
async function dashboardOrigins() {
  let policy;
  try { policy = await cachedPolicy(); } catch { return []; }
  const granted = [];
  for (const origin of policy.origins) {
    if (await api.permissions.contains({origins: [permissionPattern(origin)]})) granted.push(origin);
  }
  return granted;
}
async function installDashboardBridge() {
  const bases = await dashboardOrigins();
  const matches = bases.flatMap(base => [permissionPattern(base).replace('/*', '/'), permissionPattern(base).replace('/*', '/extension/*')]);
  const registered = await api.scripting.getRegisteredContentScripts({ids: ['daemon-pairing']});
  if (JSON.stringify(registered[0]?.matches) !== JSON.stringify(matches)) {
    if (registered.length) await api.scripting.unregisterContentScripts({ids: ['daemon-pairing']});
    if (matches.length) await api.scripting.registerContentScripts([{id: 'daemon-pairing', matches, js: ['dashboard-bridge.js'], runAt: 'document_idle', allFrames: false}]);
  }
  for (const base of bases) {
    for (const tab of await api.tabs.query({url: permissionPattern(base)})) {
      const url = new URL(tab.url);
      if (url.origin === base && ['/', '/extension/'].includes(url.pathname)) {
        try { await api.scripting.executeScript({target: {tabId: tab.id}, files: ['dashboard-bridge.js']}); } catch { /* Tab may have closed. */ }
      }
    }
  }
}
// The administrator's name for this browser (e.g. laptop-firefox), else os-browser.
async function defaultName() {
  try {
    const {defaultName: name} = await api.storage.managed.get('defaultName');
    if (typeof name === 'string' && name.trim()) return name.trim().slice(0, 80);
  } catch { /* No managed policy. */ }
  const os = (await api.runtime.getPlatformInfo?.().catch(() => null))?.os;
  return `${os && os !== 'linux' ? os : 'linux'}-${chromium ? 'chromium' : 'firefox'}`;
}
async function dashboardMessage(message, sender) {
  const url = new URL(sender.url);
  if (sender.id !== api.runtime.id || sender.frameId !== 0 || !sender.tab ||
      !(await dashboardOrigins()).includes(url.origin) || !['/', '/extension/'].includes(url.pathname)) {
    throw new Error('Dashboard pairing is available only on allowed daemons.');
  }
  // The node ID lets the dashboard mark this browser's own entry.
  if (message.action === 'discover') return {origin: api.runtime.getURL('').replace(/\/$/, ''), connected: !!registration, node: registration?.id || null, browser: chromium ? 'Chromium' : 'Firefox'};
  if (message.action !== 'approve' || !/^[a-f0-9]{64}$/.test(message.code)) throw new Error('Invalid pairing request.');
  if (registration) throw new Error('Already connected. Stop sharing in the extension before pairing again.');
  if (Date.now() - lastDashboardRequest < 5000) throw new Error('A pairing request is already being shown.');
  lastDashboardRequest = Date.now();
  // The popup started this: its Connect click was the approval.
  const {pairIntent: intent} = await api.storage.session.get('pairIntent');
  if (intent?.expires > Date.now() && intent.server === url.origin) {
    await api.storage.session.remove('pairIntent');
    sharing.control = intent.control;
    await api.storage.local.set({shareControl: sharing.control});
    await connect({server: url.origin, code: message.code, name: intent.name, remember: intent.remember});
    return {pending: false, connected: true, where: 'connected'};
  }
  await api.storage.session.set({dashboardPairing: {server: url.origin, code: message.code, remember: message.remember === true, control: message.control !== false, expires: Date.now() + 300000}});
  approvalPending = Date.now() + 300000;
  await badge();
  record('Dashboard requested pairing — waiting for your approval');
  return {pending: true, where: await openApproval(sender.tab.windowId)};
}

// The toolbar popup where the browser allows opening it, else an extension tab.
async function openApproval(windowId) {
  try { await api.action.openPopup(windowId ? {windowId} : {}); return 'popup'; } catch { /* Not allowed here. */ }
  await api.tabs.create({url: api.runtime.getURL('popup.html?tab'), windowId});
  return 'tab';
}

async function daemonPolicy() {
  const local = await api.storage.local.get(['daemonAllowlist', 'daemonAllowlistMode', 'daemonDiscoveryOrigin', 'managedAllowlistSeen']);
  let managed = {};
  try { managed = await api.storage.managed.get(['allowedDaemonOriginsMode', 'allowedDaemonOrigins', 'daemonDiscoveryOrigin']); } catch {
    if (local.managedAllowlistSeen) throw new Error('Managed daemon allowlist is unavailable. Connections are blocked until policy is restored.');
  }
  const hasManagedPolicy = Object.hasOwn(managed, 'allowedDaemonOriginsMode') ||
    Object.hasOwn(managed, 'allowedDaemonOrigins') || Object.hasOwn(managed, 'daemonDiscoveryOrigin');
  if (hasManagedPolicy) {
    if (!local.managedAllowlistSeen) await api.storage.local.set({managedAllowlistSeen: true});
    const mode = managed.allowedDaemonOriginsMode || 'custom';
    if (mode === 'auto') {
      const discoveryOrigin = NodePolicy.serverURL(managed.daemonDiscoveryOrigin || '');
      try { return {managed: true, mode, discoveryOrigin, origins: await discoverDaemonOrigins(discoveryOrigin), refreshedAt: discoveryCache.fetchedAt}; }
      catch (error) { return {managed: true, mode, discoveryOrigin, origins: [], error: `Could not load daemon origins from ${discoveryOrigin}: ${error.message}`}; }
    }
    if (mode !== 'custom') throw new Error('Managed daemon origin mode is invalid.');
    return {managed: true, mode, origins: NodePolicy.daemonOrigins(managed.allowedDaemonOrigins || [])};
  }
  if (local.managedAllowlistSeen) throw new Error('Managed daemon allowlist was removed. Connections are blocked until policy is restored.');
  const mode = local.daemonAllowlistMode || 'custom';
  if (mode === 'auto') {
    const discoveryOrigin = NodePolicy.serverURL(local.daemonDiscoveryOrigin || '');
    try { return {managed: false, mode, discoveryOrigin, origins: await discoverDaemonOrigins(discoveryOrigin), refreshedAt: discoveryCache.fetchedAt}; }
    catch (error) { return {managed: false, mode, discoveryOrigin, origins: [], error: `Could not load daemon origins from ${discoveryOrigin}: ${error.message}`}; }
  }
  return {managed: false, mode: 'custom', origins: NodePolicy.daemonOrigins(local.daemonAllowlist || [])};
}
async function discoverDaemonOrigins(discoveryOrigin) {
  if (discoveryCache?.origin === discoveryOrigin && discoveryCache.expires > Date.now()) {
    if (discoveryCache.error) throw new Error(discoveryCache.error);
    return discoveryCache.origins;
  }
  try {
    const response = await fetch(`${discoveryOrigin}/api/extension/config`, {cache: 'no-store', credentials: 'omit', redirect: 'error'});
    if (!response.ok) throw new Error(`server returned HTTP ${response.status}`);
    const result = await response.json();
    const origins = NodePolicy.daemonOrigins(result.origins);
    if (!origins.includes(discoveryOrigin)) throw new Error('the discovery server did not include itself in its origin list');
    discoveryCache = {origin: discoveryOrigin, origins, fetchedAt: Date.now(), expires: Number.POSITIVE_INFINITY};
    return origins;
  } catch (error) {
    discoveryCache = {origin: discoveryOrigin, error: error.message, expires: Date.now() + 30000};
    throw error;
  }
}
// Read once per change, not per request: live views send many small messages.
function cachedPolicy() {
  if (!policyCache) {
    policyCache = daemonPolicy().then(policy => {
      daemons = new Set(policy.origins);
      if (policy.error) policyCache = null;
      return policy;
    },
      error => { policyCache = null; throw error; });
  }
  return policyCache;
}
async function updateAutoOrigins(values) {
  if (!Array.isArray(values)) return;
  const policy = await cachedPolicy();
  if (policy.mode !== 'auto' || !policy.discoveryOrigin) return;
  const origins = NodePolicy.daemonOrigins(values).sort();
  if (!registration || !origins.includes(registration.server)) throw new Error('Daemon sent an invalid origin list.');
  if (discoveryCache?.origin === policy.discoveryOrigin && JSON.stringify(discoveryCache.origins) === JSON.stringify(origins)) return;
  discoveryCache = {origin: policy.discoveryOrigin, origins, fetchedAt: Date.now(), expires: Number.POSITIVE_INFINITY};
  policyCache = null;
  const updated = await cachedPolicy();
  if (!updated.origins.includes(registration.server)) {
    await stop('Daemon was removed from the automatic origin list');
    return;
  }
  await installDashboardBridge();
}
async function requireDaemon(server) {
  const policy = await cachedPolicy();
  if (policy.error) throw new Error(policy.error);
  return NodePolicy.approvedServer(server, policy.origins);
}

function nativeRequest(message) {
  if (!nativeReady || !nativePort) return Promise.reject(new Error('Firefox companion is not ready.'));
  if (nativePending.size >= 32) return Promise.reject(new Error('Firefox companion is busy.'));
  const id = crypto.randomUUID();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { nativePending.delete(id); reject(new Error('Native action timed out.')); }, 18000);
    nativePending.set(id, {resolve, reject, timer, chunks: '', size: 0});
    nativePort.postMessage({...message, id});
  });
}

function disconnectNative() {
  const port = nativePort;
  nativePort = null;
  nativeReady = false;
  for (const pending of nativePending.values()) {
    clearTimeout(pending.timer);
    pending.reject(new Error('Firefox companion disconnected.'));
  }
  nativePending.clear();
  if (port) port.disconnect();
}

async function enableNative() {
  if (chromium) throw new Error('The companion is for Firefox.');
  if (nativeReady) return;
  if (nativeConnecting) return nativeConnecting;
  const connecting = new Promise((resolve, reject) => {
    const port = api.runtime.connectNative('dev.pschmitt.browser_daemon');
    nativePort = port;
    const timer = setTimeout(() => { disconnectNative(); reject(new Error('Firefox companion did not start.')); }, 18000);
    port.onMessage.addListener(message => {
      if (nativePort !== port) return;
      if (message.type === 'ready' && !nativeReady) {
        nativeReady = true;
        clearTimeout(timer);
        resolve();
        return;
      }
      const pending = nativePending.get(message.id);
      if (!pending || typeof message.chunk !== 'string') return;
      pending.size += message.chunk.length;
      if (pending.size > 8 * 1024 * 1024) { void stop('Native response is too large'); return; }
      pending.chunks += message.chunk;
      if (message.done) {
        clearTimeout(pending.timer);
        nativePending.delete(message.id);
        try {
          const result = JSON.parse(pending.chunks);
          if (result.error) pending.reject(new Error(result.error));
          else pending.resolve(result.result);
        } catch { pending.reject(new Error('Invalid native response.')); }
      }
    });
    port.onDisconnect.addListener(() => {
      clearTimeout(timer);
      const detail = api.runtime.lastError?.message;
      reject(new Error(detail || 'Companion unavailable. Install it and restart Firefox with MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1 and --remote-debugging-port 9222.'));
      if (nativePort === port) {
        nativePort = null;
        nativeReady = false;
        publishSafely();
      }
    });
  });
  nativeConnecting = connecting;
  try { await connecting; }
  finally { if (nativeConnecting === connecting) nativeConnecting = null; }
}

async function connectNativeForRegistration() {
  if (chromium || !registration || nativeReady) return;
  try {
    await enableNative();
    if (!registration) return;
    await syncNativeGrants();
    publishSafely();
  } catch {
    // The extension session remains useful without trusted Firefox input.
    // The handoff page reports the missing companion and DOM input stays available.
    publishSafely();
  }
}

async function syncNativeGrants() {
  if (!nativeReady) return;
  try {
    await nativeRequest({type: 'grants', grants: [...shared].filter(([, grant]) => grant.origin).map(([tab, grant]) => ({
      tab, origin: grant.origin, control: grant.control, expires_at: registration.expires_at || Math.floor(Date.now() / 1000) + 300,
    }))});
  } catch {
    await stop('Could not synchronize native tab permissions');
    throw new Error('Native tab permission update failed; pair again to reconnect.');
  }
}

function publishSafely() { void publish().catch(() => stop('Could not update shared tabs')); }

let published = [];
let approvalPending = 0;
const toolbarIcon = {bitmaps: null};
async function toolbarBitmaps() {
  const icon = api.runtime.getManifest().action?.default_icon;
  toolbarIcon.bitmaps ||= Promise.all([16, 32, 48].map(async size => {
    const path = typeof icon === 'string' ? icon : icon?.[size] || icon?.[32] || 'icon.png';
    const image = await (await fetch(api.runtime.getURL(path))).blob();
    return [size, await createImageBitmap(image)];
  }));
  return toolbarIcon.bitmaps;
}
// The mascot with a state mark in the top-right corner: an orange dot while a
// viewer watches, a red one while it may also control, a purple "?" while a
// dashboard asks to pair and a red "!" after a failure. Offline is the
// mascot gray and dimmed.
// While traffic goes through a proxy: a purple dot with an arrow in the bottom-right corner.
function proxyEmblem(ctx, size) {
  const r = size * 0.27, cx = size - r - size * 0.02, cy = size - r - size * 0.02, lw = Math.max(1, size / 16), g = r * 0.55;
  ctx.fillStyle = 'rgba(0,0,0,.45)';
  ctx.beginPath(); ctx.arc(cx, cy, r + lw * 0.9, 0, Math.PI * 2); ctx.fill();
  ctx.fillStyle = '#7c5cff';
  ctx.beginPath(); ctx.arc(cx, cy, r, 0, Math.PI * 2); ctx.fill();
  ctx.strokeStyle = '#fff'; ctx.lineWidth = lw * 1.1; ctx.lineCap = 'round'; ctx.lineJoin = 'round';
  ctx.beginPath();
  ctx.moveTo(cx - g, cy); ctx.lineTo(cx + g, cy);
  ctx.moveTo(cx + g * 0.1, cy - g * 0.85); ctx.lineTo(cx + g, cy); ctx.lineTo(cx + g * 0.1, cy + g * 0.85);
  ctx.stroke();
}
function toolbarFrame(bitmap, size, state, proxied = false) {
  const canvas = new OffscreenCanvas(size, size);
  const ctx = canvas.getContext('2d', {willReadFrequently: true});
  ctx.drawImage(bitmap, 0, 0, size, size);
  if (state === 'offline') {
    const frame = ctx.getImageData(0, 0, size, size), px = frame.data;
    for (let i = 0; i < px.length; i += 4) {
      const gray = 0.3 * px[i] + 0.59 * px[i + 1] + 0.11 * px[i + 2];
      px[i] = px[i + 1] = px[i + 2] = gray;
      px[i + 3] *= 0.5;
    }
    ctx.putImageData(frame, 0, 0);
    return frame;
  }
  const dots = {view: '#f59e0b', control: '#e11d48'};
  const bubbles = {approval: ['?', '#6d4aff'], error: ['!', '#e11d48']};
  if (dots[state]) {
    const r = size * 0.2, cx = size - r - 0.5, cy = r + 0.5;
    ctx.fillStyle = dots[state]; ctx.strokeStyle = '#fff'; ctx.lineWidth = Math.max(1, size / 16);
    ctx.beginPath(); ctx.arc(cx, cy, r, 0, Math.PI * 2); ctx.fill(); ctx.stroke();
  } else if (bubbles[state]) {
    const [glyph, color] = bubbles[state], r = size * 0.27, cx = size - r - 0.5, cy = r + 0.5;
    ctx.fillStyle = color;
    ctx.beginPath(); ctx.arc(cx, cy, r, 0, Math.PI * 2); ctx.fill();
    ctx.fillStyle = '#fff'; ctx.font = `bold ${Math.round(size * 0.42)}px sans-serif`;
    ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
    ctx.fillText(glyph, cx, cy + size * 0.03);
  }
  if (proxied) proxyEmblem(ctx, size);
  return ctx.getImageData(0, 0, size, size);
}
async function drawToolbarIcon(state, proxied = false, tabId = null) {
  try {
    const bitmaps = await toolbarBitmaps();
    await api.action.setIcon({imageData: Object.fromEntries(bitmaps.map(([size, bitmap]) =>
      [size, toolbarFrame(bitmap, size, state, proxied)])), ...(tabId === null ? {} : {tabId})});
  } catch {
    if (tabId !== null) throw new Error('tab icon');
    // Cosmetic only: fall back to the plain mascot.
    await api.action.setIcon({path: api.runtime.getManifest().action?.default_icon || 'icon.png'}).catch(() => {});
  }
}
function toolbarState() {
  if (!registration) return approvalPending > Date.now() ? 'approval' : failed ? 'error' : 'offline';
  if (!clientConnected) return 'idle';
  return [...shared.values()].some(grant => grant.control && !grant.paused) ? 'control' : 'view';
}
const toolbarTitles = {
  approval: 'Browser node: a dashboard asks to connect — click to answer',
  error: 'Browser node: the connection failed — click for details',
  offline: 'Browser node: not connected to the daemon',
  idle: 'Browser node: connected — waiting for a client',
  view: 'Browser node: connected — a client is viewing this browser',
  control: 'Browser node: connected — a client is controlling this browser',
};
// Whether traffic goes through a proxy: for every tab by the browser's own pick,
// and on Firefox tab by tab where a tab has its own.
const proxiedBy = pick => !!(registration && proxyOffer && pick);
const iconTabs = new Set();
async function syncTabIcons() {
  if (chromium) return;
  const state = toolbarState(), global = proxiedBy(proxyChoice);
  for (const id of new Set([...iconTabs, ...tabProxies.keys()])) {
    const want = proxiedBy(pickFor(id));
    try {
      if (want !== global) { await drawToolbarIcon(state, want, id); iconTabs.add(id); }
      else if (iconTabs.delete(id)) await api.action.setIcon({tabId: id, imageData: null});
    } catch { iconTabs.delete(id); }
  }
}
// The connection state is the icon's mark. The badge text is per tab: ON while the
// tab is shared (red if a client may control it, green if view only), RUN while a
// client command runs on it. (There is no WAIT: the daemon never tells the
// extension that a client waits for a person.)
const tabBadges = new Map();
function badgeFor(id) {
  const grant = shared.get(id);
  if (!registration || !grant || grant.paused) return null;
  if ([...runs].some(run => run.tab === id && !run.cancelled)) return {text: 'RUN', color: '#2563eb'};
  return {text: 'ON', color: grant.control ? '#e11d48' : '#16a34a'};
}
async function syncTabBadges() {
  const want = new Map();
  for (const id of shared.keys()) { const badge = badgeFor(id); if (badge) want.set(id, badge); }
  const jobs = [];
  for (const id of [...tabBadges.keys()]) {
    if (want.has(id)) continue;
    tabBadges.delete(id);
    jobs.push(api.action.setBadgeText({text: '', tabId: id}).catch(() => {}));
  }
  for (const [id, badge] of want) {
    const old = tabBadges.get(id);
    if (old?.text === badge.text && old.color === badge.color) continue;
    tabBadges.set(id, badge);
    jobs.push(Promise.all([api.action.setBadgeText({text: badge.text, tabId: id}),
      api.action.setBadgeBackgroundColor({color: badge.color, tabId: id})]).catch(() => tabBadges.delete(id)));
  }
  await Promise.all(jobs);
}
async function badge() {
  const state = toolbarState(), proxied = proxiedBy(proxyChoice);
  await api.action.setBadgeText({text: ''});
  await api.action.setBadgeBackgroundColor({color: [0, 0, 0, 0]});
  await drawToolbarIcon(state, proxied);
  await api.action.setTitle({title: toolbarTitles[state] + (proxied ? ' — traffic goes through a proxy' : '')});
  await syncTabIcons();
  await syncTabBadges();
  void syncShareMenu();
}

async function detach(tab) {
  stopTabAudio(tab);
  stopFileTab(tab);
  for (const [channel, owner] of channels) if (owner === tab) { channels.delete(channel); stopCast(channel); }
  for (const [channel, owner] of automations) if (owner === tab) automations.delete(channel);
  leftovers.delete(tab);
  hooked.delete(tab);
  castViewers.delete(tab);
  screencasts.delete(tab);
  if (!attached.delete(tab)) return;
  try { await api.debugger.detach({tabId: tab}); } catch { /* Already closed/detached. */ }
}

// Routing this browser through the daemon's HTTP proxy (proxy.js), only while
// connected: the choice is remembered, the daemon's offer (with its login) is
// not kept past the connection. Chromium takes one browser-wide setting and
// answers the proxy's login itself; Firefox decides for every request.
let proxyChoice = null;
let proxyOffer = null;
const proxyTried = new Set();
const proxyPermissions = () => ({permissions: chromium ? ['proxy', 'webRequest', 'webRequestAuthProvider'] : ['proxy']});
const proxyReady = api.storage.local.get('proxyChoice').then(saved => {
  proxyChoice = typeof saved.proxyChoice === 'string' && saved.proxyChoice ? saved.proxyChoice : null;
});

// The daemon proxy's login, when the browser is asked for it (a 407).
function proxyCredentials(details) {
  const offer = proxyOffer;
  if (!details.isProxy || details.challenger?.host !== offer?.host || details.challenger?.port !== offer?.port || !proxyChoice) return {};
  // A login the proxy refused is not offered again for the same request.
  if (proxyTried.has(details.requestId)) return {cancel: true};
  if (proxyTried.size > 512) proxyTried.clear();
  proxyTried.add(details.requestId);
  return {authCredentials: {username: NodeProxy.identity(offer, proxyChoice), password: offer.password}};
}
// Chromium answers asynchronously (asyncBlocking), Firefox with a return value.
const proxyLogin = chromium ? (details, callback) => callback(proxyCredentials(details)) : proxyCredentials;

// Firefox only: a tab's own pick (a proxy id, `direct`, or null for no proxy at
// all) over the browser's.
const tabProxies = new Map();
const pickFor = tab => tabProxies.has(tab) ? tabProxies.get(tab) : proxyChoice;
// Nothing is returned for a request this extension has no say in (no pick, a local
// address, the daemon): Firefox then passes it on to the next proxy extension
// (FoxyProxy and the like) or connects directly. Only a tab's explicit "No proxy"
// is answered with a direct connection.
function proxyRoute(details) {
  const offer = proxyOffer;
  if (!registration || !offer) return undefined;
  if (tabProxies.has(details.tabId) && tabProxies.get(details.tabId) === null) return {type: 'direct'};
  const pick = pickFor(details.tabId);
  if (!pick) return undefined;
  let host;
  try { host = new URL(details.url).hostname; } catch { return undefined; }
  if (NodeProxy.direct(host, offer.bypass)) return undefined;
  return NodeProxy.socks(offer, pick);
}

// Listeners exist only once the optional permissions are granted.
function ensureProxyListeners() {
  // Both ask for the login when the proxy answers 407: Firefox does not always
  // send the header proxyRoute gives it, and would show its own prompt.
  const auth = api.webRequest?.onAuthRequired;
  if (auth && !auth.hasListener(proxyLogin)) auth.addListener(proxyLogin, {urls: ['<all_urls>']}, [chromium ? 'asyncBlocking' : 'blocking']);
  if (!chromium && api.proxy?.onRequest && !api.proxy.onRequest.hasListener(proxyRoute)) {
    api.proxy.onRequest.addListener(proxyRoute, {urls: ['<all_urls>']});
  }
}

async function clearBrowserProxy() {
  if (chromium && api.proxy?.settings) await api.proxy.settings.clear({scope: 'regular'});
}

// Chromium lets one extension control the proxy settings (FoxyProxy and the like
// compete for them): when another has them, ours cannot take effect.
let proxyBlocked = false;
async function applyProxy() {
  await proxyReady;
  ensureProxyListeners();
  // The daemon routes by what this browser told it (see proxy.js, identity).
  if (registration && proxyOffer?.user) send({type: 'proxy', choice: proxyChoice});
  if (!chromium || !api.proxy?.settings) return;
  const offer = proxyOffer;
  proxyBlocked = false;
  if (!registration || !offer || !proxyChoice) return clearBrowserProxy();
  const control = await Promise.resolve(api.proxy.settings.get?.({})).catch(() => null);
  if (control?.levelOfControl === 'controlled_by_other_extensions' || control?.levelOfControl === 'not_controllable') {
    proxyBlocked = true;
    record('Another extension controls the browser\'s proxy settings: turn it off to route through the daemon');
    return;
  }
  await api.proxy.settings.set({scope: 'regular', value: {mode: 'fixed_servers', rules: {
    singleProxy: {scheme: 'http', host: offer.host, port: offer.port},
    bypassList: NodeProxy.bypass(offer.bypass),
  }}});
}

// A tab's pick is kept on the tab itself (Firefox's session store), so it survives a
// restart or a reopened tab; the tab ids change, the stored value follows the tab.
async function saveTabProxy(tab, pick) {
  try {
    if (!api.sessions?.setTabValue) return;
    if (pick === undefined) await api.sessions.removeTabValue(tab, 'proxy');
    else await api.sessions.setTabValue(tab, 'proxy', pick === null ? 'none' : pick);
  } catch { /* The tab is gone. */ }
}
async function loadTabProxy(tab) {
  if (!api.sessions?.getTabValue || !proxyOffer || tabProxies.has(tab)) return;
  try {
    const value = await api.sessions.getTabValue(tab, 'proxy');
    if (value === 'none') tabProxies.set(tab, null);
    else if (typeof value === 'string' && (value === NodeProxy.DIRECT || proxyOffer.proxies.some(p => p.id === value))) tabProxies.set(tab, value);
    else return;
    void badge();
  } catch { /* The tab is gone. */ }
}
async function restoreTabProxies() {
  if (!api.sessions?.getTabValue) return;
  for (const tab of await api.tabs.query({})) await loadTabProxy(tab.id);
}

// The tab's context menu (Firefox), on the tab and on its page: share it, and pick
// its proxy.
const menus = api.menus || api.contextMenus;
const MENU_CONTEXTS = chromium ? ['page'] : ['tab', 'page'];
// The toolbar button's own menu has the entry too.
const SHARE_CONTEXTS = [...MENU_CONTEXTS, 'action'];
function shareMenuState(tab) {
  const on = !!tab && shared.has(tab.id);
  return {title: on ? 'Stop sharing this tab' : 'Share this tab with browser-daemon', enabled: !!registration && !!tab && (on || safeTab(tab))};
}
// Chromium has no menu-shown event: the entry follows the tab in front instead.
async function syncShareMenu() {
  if (!menus || menus.onShown) return;
  const [tab] = await api.tabs.query({active: true, lastFocusedWindow: true});
  await menus.update('bd-share', shareMenuState(tab)).catch(() => {});
}
const menuProxies = [];
function proxyLabel(pick) {
  if (!pick) return 'No proxy';
  if (pick === NodeProxy.DIRECT) return proxyOffer?.node ? `${proxyOffer.node} (this daemon)` : 'The daemon’s own network';
  return proxyOffer?.proxies.find(p => p.id === pick)?.name || pick;
}
function buildTabMenu() {
  if (!menus) return;
  menus.removeAll().then(() => {
    menuProxies.length = 0;
    menus.create({id: 'bd-share', ...shareMenuState(null), contexts: SHARE_CONTEXTS});
    void syncShareMenu();
    // The per-tab proxy is Firefox's (Chromium has one browser-wide setting).
    if (!proxyOffer || chromium) return;
    menus.create({id: 'bd-proxy', title: 'Proxy for this tab', contexts: MENU_CONTEXTS});
    const entries = [['follow', 'Default'], ['none', 'No proxy'], [NodeProxy.DIRECT, proxyLabel(NodeProxy.DIRECT)],
      ...proxyOffer.proxies.map(p => [p.id, p.name])];
    for (const [id, title] of entries) {
      menuProxies.push(id);
      menus.create({id: `bd-proxy:${id}`, parentId: 'bd-proxy', title, contexts: MENU_CONTEXTS, type: 'radio'});
    }
  }).catch(() => {});
}
function tabMenuShown(info, tab) {
  if (!tab || !(info.contexts || []).some(c => SHARE_CONTEXTS.includes(c))) return;
  void menus.update('bd-share', shareMenuState(tab));
  if (menuProxies.length) {
    const own = tabProxies.has(tab.id) ? (tabProxies.get(tab.id) ?? 'none') : 'follow';
    void menus.update('bd-proxy:follow', {title: `Default (${proxyLabel(proxyChoice)})`});
    for (const id of menuProxies) void menus.update(`bd-proxy:${id}`, {checked: id === own});
  }
  void menus.refresh?.();
}
async function tabMenuClicked(info, tab) {
  if (!tab) return;
  if (info.menuItemId === 'bd-share') {
    await setTabShared(tab, !shared.has(tab.id));
  } else if (typeof info.menuItemId === 'string' && info.menuItemId.startsWith('bd-proxy:')) {
    const id = info.menuItemId.slice('bd-proxy:'.length);
    // The browser gives requests to the extension only with this permission, which
    // a fresh install lacks: ask for it in the click itself (it resolves true
    // when it is granted already).
    if (id !== 'follow' && id !== 'none' && !(await api.permissions.request(proxyPermissions()))) {
      record('Proxy access was not granted: the tab keeps its connection');
      return;
    }
    ensureProxyListeners();
    if (id === 'follow') tabProxies.delete(tab.id);
    else tabProxies.set(tab.id, id === 'none' ? null : id);
    void saveTabProxy(tab.id, id === 'follow' ? undefined : id === 'none' ? null : id);
    // Open connections of the tab keep their route; its next ones follow the pick.
    await api.webRequest?.handlerBehaviorChanged?.();
    void badge();
  }
}

async function takeProxyOffer(value, origins) {
  await proxyReady;
  if (!value) { proxyOffer = null; buildTabMenu(); return clearBrowserProxy(); }
  const offer = NodeProxy.offer(value, registration.server);
  const daemons = [registration.server, ...(Array.isArray(origins) ? origins : [])].flatMap(url => {
    try { return [new URL(url).hostname]; } catch { return []; }
  });
  proxyOffer = {...offer, bypass: [...daemons, offer.host]};
  await restoreTabProxies();
  buildTabMenu();
  await applyProxy();
  void badge();
}

async function stop(reason = 'Disconnected', retry = false) {
  generation++;
  const clearedAlarm = api.alarms.clear('node-reconnect');
  status = reason;
  failed = /could not|fail|invalid|timed out|stopped answering|too large|revoked|not granted|no longer|expired|differs/i.test(reason);
  record(reason);
  clientConnected = false;
  pendingConnection = null;
  clearTimeout(pendingTimer);
  const old = socket;
  socket = null;
  registration = null;
  bdSignals.detach();
  proxyOffer = null;
  tabProxies.clear();
  buildTabMenu();
  void clearBrowserProxy().catch(() => {});
  clearInterval(heartbeat);
  clearTimeout(expiryTimer);
  for (const id of shared.keys()) cancelTabCommands(id);
  shared.clear();
  published = [];
  for (const channel of casts.keys()) stopCast(channel);
  channels.clear();
  castViewers.clear();
  for (const tab of mediaAudio.keys()) stopTabAudio(tab);
  for (const tab of fileTabs.keys()) stopFileTab(tab);
  disconnectNative();
  if (old) old.close();
  await clearedAlarm;
  await Promise.all([...attached].map(detach));
  await badge();
  if (retry) {
    const {rememberedNode} = await api.storage.local.get('rememberedNode');
    if (rememberedNode && !rememberedNode.paused) {
      await api.alarms.create('node-reconnect', {delayInMinutes: 1});
    }
  }
}

function send(value) {
  if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify(value));
}

// Only the newest run sends: an older one that finishes later holds an older list.
let publishRun = 0;
async function publish() {
  const currentGeneration = generation;
  if (!registration) return;
  const run = ++publishRun;
  const outdated = () => generation !== currentGeneration || run !== publishRun;
  await requireDaemon(registration.server);
  if (outdated()) return;
  const tabs = [];
  const icons = [];
  for (const [id, grant] of shared) {
    try {
      const tab = await api.tabs.get(id);
      // Sharing belongs to the tab and follows it across sites. While it shows a
      // page that must never be shared (a daemon, loopback, browser pages) it is
      // paused: unlisted, and nothing is read from it or sent to it.
      grant.paused = !safeTab(tab);
      if (grant.paused) continue;
      grant.origin = new URL(tab.url).origin;
      if (!chromium && grant.control) void hookPasskeys(id).catch(() => hooked.delete(id));
      if (shared.get(id) === grant) {
        const rawFavicon = faviconURL(tab.favIconUrl);
        const snapshot = {id, title: (tab.title || '').slice(0, 1024), url: tab.url.slice(0, 8192), favicon: rawFavicon.startsWith('data:') ? '' : rawFavicon, control: grant.control, active: tab.active === true, index: tab.index, window_id: tab.windowId, pinned: tab.pinned === true};
        tabs.push(snapshot);
        if (rawFavicon) icons.push({id, grant, known: knownFavicon(tab.favIconUrl), source: tab.favIconUrl});
      }
    } catch { shared.delete(id); await detach(id); }
  }
  if (outdated()) return;
  await syncNativeGrants();
  if (outdated()) return;
  published = tabs;
  for (const tab of mediaAudio.keys()) if (!tabs.some(t => t.id === tab)) stopTabAudio(tab);
  for (const tab of fileTabs.keys()) if (!tabs.some(t => t.id === tab && t.control)) stopFileTab(tab);
  send({type: 'tabs', tabs, native_control: nativeReady, can_open: canOpen(), follow: sharing.follow, audio: sharing.audio, files: sharing.files, public_grant: sharing.public ? publicGrant : null});
  const sendIcons = list => {
    const favicons = list.filter(({id, grant, favicon}) => favicon.startsWith('data:') && shared.get(id) === grant).map(({id, favicon}) => ({id, favicon}));
    for (let i = 0; i < favicons.length; i += 4) send({type: 'favicons', favicons: favicons.slice(i, i + 4)});
  };
  // The list replaced the icons too: the ones at hand go right behind it, and the
  // rest when their sites have answered.
  sendIcons(icons.filter(icon => icon.known).map(icon => ({...icon, favicon: icon.known})));
  const missing = icons.filter(icon => !icon.known);
  if (missing.length) {
    void Promise.all(missing.map(async icon => ({...icon, favicon: await tabFavicon(icon.source)})))
      .then(list => { if (!outdated()) sendIcons(list); }).catch(() => {});
  }
  await badge();
}

function safeURL(url) {
  if (!NodePolicy.pageURL(url)) return false;
  // A controller must never read its own pairing UI, a dashboard's credential,
  // or a code printed in a localhost daemon page.
  const u = new URL(url);
  return !NodePolicy.localHost(u.hostname) &&
    ![...daemons, ...(registration ? [registration.server] : [])].some(origin =>
      new URL(origin).hostname.replace(/\.$/, '') === u.hostname.replace(/\.$/, ''));
}
const protectedNavigations = new Set();
function safeTab(tab) { return !protectedNavigations.has(tab.id) && !tab.incognito && safeURL(tab.url); }

async function wakeDiscardedTab(id, tab) {
  if (chromium || !tab.discarded) return;
  const previous = sharing.follow ? null
    : (await api.tabs.query({active: true, windowId: tab.windowId}))[0]?.id ?? null;
  let finish;
  let timer;
  let cleanup = () => {};
  let settled = false;
  const loaded = new Promise((resolve, reject) => {
    finish = error => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      error ? reject(error) : resolve();
    };
    const onUpdated = (updatedId, change) => {
      if (updatedId !== id || change.status !== 'complete') return;
      void api.tabs.get(id).then(current => {
        if (!current.discarded) finish();
      }, finish);
    };
    api.tabs.onUpdated.addListener(onUpdated);
    timer = setTimeout(() => finish(new Error('Firefox did not load the discarded tab.')), 30000);
    void api.tabs.get(id).then(current => {
      if (!current.discarded && current.status === 'complete') finish();
    }, finish);
    cleanup = () => api.tabs.onUpdated.removeListener(onUpdated);
  });
  try {
    await api.tabs.update(id, {active: true});
    const current = await api.tabs.get(id);
    if (!current.discarded && current.status === 'complete') finish();
    await loaded;
    if (previous !== null && previous !== id) await api.tabs.update(previous, {active: true});
  } finally {
    clearTimeout(timer);
    cleanup();
  }
}

async function grantFor(command) {
  if (command.public_grant && (!sharing.public || command.public_grant !== publicGrant)) throw new Error("Public sharing ended.");
  if (registration) await requireDaemon(registration.server);
  const grant = shared.get(command.tab);
  if (!registration || (registration.expires_at !== 0 && Date.now() >= registration.expires_at * 1000) ||
      !grant || !NodePolicy.allowed(command, grant.control)) throw new Error('Tab grant does not permit this action.');
  const tab = await api.tabs.get(command.tab);
  if (!safeTab(tab) || shared.get(command.tab) !== grant) throw new Error('Tab is paused or sharing ended.');
  if (!['move', 'pin', 'close', 'suggest'].includes(command.action)) await wakeDiscardedTab(command.tab, tab);
  const current = await api.tabs.get(command.tab);
  if (!safeTab(current) || shared.get(command.tab) !== grant || grant.paused) throw new Error('Tab is paused or sharing ended.');
  grant.origin = new URL(current.url).origin;
  return grant;
}

async function addressSuggestions(query) {
  if (android) return [];
  const saved = await api.storage.local.get('addressSuggestions');
  if (saved.addressSuggestions !== true) return [];
  const text = query.trim().slice(0, 200);
  const [bookmarks, history] = await Promise.all([
    api.permissions.contains({permissions: ['bookmarks']})
      .then(allowed => allowed ? api.bookmarks.search(text) : []).catch(() => []),
    api.permissions.contains({permissions: ['history']})
      .then(allowed => allowed ? api.history.search({text, startTime: 0, maxResults: 12}) : []).catch(() => []),
  ]);
  const seen = new Set(), items = [];
  for (const [records, kind] of [[bookmarks, 'bookmark'], [history, 'history']]) {
    for (const item of records) {
      if (!item.url || !safeURL(item.url) || seen.has(item.url)) continue;
      seen.add(item.url);
      items.push({title: item.title || '', url: item.url, kind});
      if (items.length === 8) return items;
    }
  }
  return items;
}

// rbw's shared extension files (vendor/rbw, copied into the package): their text
// for the paths that evaluate code through CDP instead of injecting a file.
const vendored = new Map();
async function vendoredSource(name) {
  if (!vendored.has(name)) vendored.set(name, fetch(api.runtime.getURL(name)).then(r => r.text()));
  return vendored.get(name);
}
// The page asks a live view with control to use the vault while it is watching
// (__bdPasskeyAlive stays fresh); otherwise the browser handles the request.
function passkeyHook() {
  const shim = globalThis.rbwPasskeyShim;
  delete globalThis.rbwPasskeyShim;
  const c = navigator.credentials;
  if (!c || globalThis.__bdPasskeyRepair) return;
  const waiting = new Map();
  let current;
  const b64url = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf.buffer ? buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength) : buf)))
    .replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  // answer: true = let the browser handle it (its authenticator has the passkey now),
  // false = cancelled, an object = the signed assertion to resolve with.
  globalThis.__bdPasskeyAnswer = (id, answer = true) => { const go = waiting.get(id); waiting.delete(id); go?.(answer); };
  const viewed = () => Date.now() - (globalThis.__bdPasskeyAlive || 0) < 8000;
  // Extensions such as rbw install their own handler after document creation.
  // Refresh from the live-view heartbeat, wrapping their handler as our fallback.
  const repair = () => {
    if (c.get === current) return;
    const get = c.get.bind(c);
    const hook = function (opts) {
      // A later extension may have captured an older wrapper. Bypass that wrapper
      // when falling back, so a request is never offered to the view twice.
      if (hook !== current) return get(opts);
      const pk = opts && opts.publicKey;
      // A conditional request (the passkey among a login field's suggestions) only where
      // the view offers it itself (__bdPasskeyOffer: a shared browser, whose suggestions
      // are not in the picture); elsewhere the browser shows them.
      const conditional = opts?.mediation === "conditional";
      if (!pk || (conditional && !globalThis.__bdPasskeyOffer) || !viewed() || typeof globalThis.__bdPasskey !== "function") return get(opts);
      const id = Math.random().toString(36).slice(2);
      let req;
      try {
        req = { id, rpId: pk.rpId || location.hostname, challenge: b64url(pk.challenge), allow: (pk.allowCredentials || []).map((x) => b64url(x.id)), conditional };
      } catch { return get(opts); }
      return new Promise((go, fail) => {
        waiting.set(id, go);
        setTimeout(() => globalThis.__bdPasskeyAnswer(id), 330000);
        // The page gave up (e.g. a conditional request it replaces): so does the view.
        opts.signal?.addEventListener("abort", () => {
          if (!waiting.delete(id)) return;
          try { globalThis.__bdPasskey(JSON.stringify({ id, cancel: true })); } catch {}
          fail(opts.signal.reason ?? new DOMException("The operation was aborted.", "AbortError"));
        }, { once: true });
        // A held conditional request goes back to the browser once nobody watches.
        if (conditional) {
          const check = setInterval(() => {
            if (!waiting.has(id)) clearInterval(check);
            else if (!viewed()) { clearInterval(check); globalThis.__bdPasskeyAnswer(id); }
          }, 4000);
        }
        try { globalThis.__bdPasskey(JSON.stringify(req)); } catch { globalThis.__bdPasskeyAnswer(id); }
      }).then((answer) => answer === true ? get(opts)
        : answer && typeof answer === "object" ? shim.credential(answer, "get")
        : Promise.reject(new DOMException("The operation either timed out or was not allowed.", "NotAllowedError")));
    };
    Object.defineProperty(c, "get", { configurable: true, writable: true, value: hook });
    current = hook;
  };
  // The vault is a platform authenticator with user verification: say so, or sites
  // such as GitHub warn of "partial passkey support" in a browser without one.
  if (globalThis.PublicKeyCredential) shim.patchPlatformAuthenticator(async () => true);
  globalThis.__bdPasskeyRepair = repair;
  repair();
}
const passkeyHookSource = async () => `${await vendoredSource('passkey-shim.js')}\n(${passkeyHook.toString()})();`;
// Only tabs shared with control; reinjected after each top-level navigation.
const hooked = new Set();
async function hookPasskeys(tab) {
  if (hooked.has(tab) || !shared.get(tab)?.control || shared.get(tab)?.paused) return;
  hooked.add(tab);
  if (!chromium) {
    try {
      await api.scripting.executeScript({target: {tabId: tab}, world: 'MAIN', func: () => {
        if (globalThis.__bdExtensionPasskeyBridge) return;
        globalThis.__bdExtensionPasskeyBridge = true;
        globalThis.__bdPasskey = payload => window.dispatchEvent(new CustomEvent('browser-daemon-passkey-request', {detail: payload}));
        window.addEventListener('browser-daemon-passkey-answer', event => {
          globalThis.__bdPasskeyAnswer?.(event.detail.id, event.detail.answer);
        });
      }});
      await api.scripting.executeScript({target: {tabId: tab}, func: () => {
        if (globalThis.__bdExtensionPasskeyRelay) return;
        globalThis.__bdExtensionPasskeyRelay = true;
        window.addEventListener('browser-daemon-passkey-request', event => {
          void (globalThis.browser || globalThis.chrome).runtime.sendMessage({type: 'passkeyHook', payload: event.detail});
        });
      }});
      await api.scripting.executeScript({target: {tabId: tab}, world: 'MAIN', files: ['passkey-shim.js']});
      await api.scripting.executeScript({target: {tabId: tab}, world: 'MAIN', func: passkeyHook});
    } catch (error) {
      hooked.delete(tab);
      throw error;
    }
    return;
  }
  if (!attached.has(tab)) { hooked.delete(tab); return; }
  const send = (method, params = {}) => api.debugger.sendCommand({tabId: tab}, method, params);
  await send('Runtime.enable');
  await send('Runtime.addBinding', {name: '__bdPasskey'});
  const source = await passkeyHookSource();
  await send('Page.addScriptToEvaluateOnNewDocument', {source});
  await send('Runtime.evaluate', {expression: source}).catch(() => {});
}

// One attachment per tab, shared by concurrent requests so input keeps its order.
function attach(tab) {
  if (attached.has(tab)) return Promise.resolve();
  if (!attaching.has(tab)) {
    attaching.set(tab, (async () => {
      try {
        await api.debugger.attach({tabId: tab}, '1.3');
        attached.add(tab);
        if (!shared.has(tab) || !registration) { await detach(tab); throw new Error('Sharing ended.'); }
        // Page events tell navigations apart before any frame of the new page.
        await api.debugger.sendCommand({tabId: tab}, 'Page.enable', {});
        await hookPasskeys(tab).catch(() => hooked.delete(tab));
      } finally { attaching.delete(tab); }
    })());
  }
  return attaching.get(tab);
}
async function cdp(tab, method, params = {}) {
  if (!attached.has(tab)) await attach(tab);
  return api.debugger.sendCommand({tabId: tab}, method, params);
}

// One short-lived routing capability per document, in the isolated world. Only
// parent-to-child messages route input; the background validates the final frame.
function installDomRoute(token) {
  const api = globalThis.browser || chrome;
  const routes = globalThis.__bdDomRoutes ||= new Map();
  if (!globalThis.__bdDomReceiver) {
    globalThis.__bdDomReceiver = event => {
      const value = event.data;
      if (event.source !== parent || typeof value?.bdDomRoute !== 'string' || typeof value.point !== 'boolean' ||
          !Number.isFinite(value.x) || !Number.isFinite(value.y)) return;
      routes.get(value.bdDomRoute)?.route(value);
    };
    addEventListener('message', globalThis.__bdDomReceiver);
  }
  const url = location.href;
  const route = ({x, y, point, focus = false, scaleX = 1, scaleY = 1}) => {
    if (location.href !== url) return;
    let element = point ? document.elementFromPoint(x, y) : document.activeElement;
    while (element?.shadowRoot) {
      const inner = point ? element.shadowRoot.elementFromPoint(x, y) : element.shadowRoot.activeElement;
      if (!inner || inner === element) break;
      element = inner;
    }
    if (element instanceof HTMLIFrameElement || element instanceof HTMLFrameElement) {
      const r = element.getBoundingClientRect();
      if (focus) element.focus();
      element.contentWindow?.postMessage({bdDomRoute: token, point, focus,
        x: point ? (x - r.left) * element.offsetWidth / r.width - element.clientLeft : 0,
        y: point ? (y - r.top) * element.offsetHeight / r.height - element.clientTop : 0,
        scaleX: scaleX * element.offsetWidth / r.width, scaleY: scaleY * element.offsetHeight / r.height}, '*');
    } else {
      void api.runtime.sendMessage({type: 'domRoute', token, x, y, scaleX, scaleY, url}).catch(() => {});
    }
  };
  if (routes.size >= 32) routes.delete(routes.keys().next().value);
  routes.set(token, {url, route});
  setTimeout(() => routes.delete(token), 2500);
  return {url};
}
// A shared-tab action aimed at an element (and maybe a frame) rather than a point.
function hasTarget(params) {
  return typeof params.selector === 'string' || typeof params.name === 'string' ||
    Number.isInteger(params.element) || params.frame !== undefined;
}
const domRoutes = new Map();
async function domAction(tab, action, params, grant) {
  const token = crypto.randomUUID();
  const frames = await api.scripting.executeScript({target: {tabId: tab, allFrames: true}, func: installDomRoute, args: [token]});
  const permittedNow = () => shared.get(tab) === grant && !grant.paused && (action === 'snapshot' || grant.control);
  if (!permittedNow()) throw new ShimError('Sharing ended.');
  const permitted = frames.filter(frame => safeURL(frame.result?.url));
  if (action === 'snapshot') {
    const wanted = params.frame === undefined ? permitted : permitted.filter(frame => frame.frameId === params.frame);
    if (!wanted.length) throw new ShimError('No such frame: take a new snapshot.');
    const results = await Promise.all(wanted.slice(0, 32).map(frame => api.scripting.executeScript({target: {tabId: tab, frameIds: [frame.frameId]},
      func: pageAction, args: [action, params, new URL(frame.result.url).origin, token]}).catch(() => [])));
    const snapshots = results.flat().filter(frame => frame?.result).map(frame => ({frame: frame.frameId, ...frame.result}));
    // One copy of each frame, within a budget: a whole page's text and every
    // element of every frame would cost an agent tens of thousands of tokens.
    let textBudget = 8000, elementBudget = Number.isInteger(params.limit) ? Math.max(1, Math.min(400, params.limit)) : 150;
    let truncated = false;
    snapshots.sort((a, b) => a.frame - b.frame);
    for (const frame of snapshots) {
      if ((frame.text || '').length > textBudget || (frame.elements || []).length > elementBudget) truncated = true;
      frame.text = (frame.text || '').slice(0, textBudget);
      frame.elements = (frame.elements || []).slice(0, elementBudget);
      textBudget -= frame.text.length;
      elementBudget -= frame.elements.length;
      if (frame.frame !== 0) delete frame.title;
      if (!frame.text) delete frame.text;
    }
    const top = snapshots.find(frame => frame.frame === 0);
    return {title: top?.title ?? '', url: top?.url ?? '', frames: snapshots.map(({title, ...frame}) => frame),
      ...(truncated ? {truncated: true, hint: 'Narrow it with params visible: true, frame, limit or text: false.'} : {})};
  }
  if (['click', 'type', 'select'].includes(action) && (hasTarget(params) || action === 'select')) {
    let frame;
    if (params.frame !== undefined) {
      frame = permitted.find(f => f.frameId === params.frame);
      if (!frame) throw new ShimError('No such frame: take a new snapshot.');
    } else if (Number.isInteger(params.element)) {
      frame = permitted.find(f => f.frameId === 0);
    } else {
      // The top document first, then its frames in order.
      const ordered = [...permitted].sort((a, b) => a.frameId - b.frameId).slice(0, 32);
      const probes = await Promise.all(ordered.map(f => api.scripting.executeScript({target: {tabId: tab, frameIds: [f.frameId]},
        func: pageAction, args: ['locate', params, new URL(f.result.url).origin, token]}).then(r => r[0]?.result?.found === true, () => false)));
      frame = ordered[probes.indexOf(true)];
    }
    if (!frame) throw new ShimError('Element not found in the page or its frames.');
    if (!permittedNow()) throw new ShimError('Sharing ended.');
    return (await api.scripting.executeScript({target: {tabId: tab, frameIds: [frame.frameId]}, func: pageAction,
      args: [action, params, new URL(frame.result.url).origin, token]}))[0]?.result;
  }
  const point = !params.selector && ['click', 'pointerMove', 'scroll'].includes(action) &&
    Number.isFinite(params.x) && Number.isFinite(params.y);
  // Selector actions deliberately address the main document; point and keyboard
  // actions follow the embedded frame under the pointer or holding focus.
  if (action === 'scroll' && !Number.isFinite(params.deltaY)) {
    return (await api.scripting.executeScript({target: {tabId: tab}, func: pageAction,
      args: [action, params, grant.origin, token]}))[0]?.result;
  }
  let timer;
  try {
    const selected = new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(new ShimError('The frame is unavailable or does not permit access.')), 2000);
      domRoutes.set(token, {tab, grant, permitted, resolve, reject});
    });
    void selected.catch(() => {});
    await api.scripting.executeScript({target: {tabId: tab}, func: (token, point, x, y, focus) => {
      globalThis.__bdDomRoutes?.get(token)?.route({point, x, y, focus});
    }, args: [token, point, params.x || 0, params.y || 0, action === 'click']});
    const frame = await selected;
    if (!safeTab(await api.tabs.get(tab)) || !permittedNow()) throw new ShimError('Sharing ended.');
    const values = point ? {...params, x: frame.x, y: frame.y,
      ...(params.path ? {path: params.path.map(p => ({x: frame.x + (p.x - params.x) * frame.scaleX,
        y: frame.y + (p.y - params.y) * frame.scaleY}))} : {})} : params;
    return (await api.scripting.executeScript({target: {tabId: tab, frameIds: [frame.id]}, func: pageAction,
      args: [action, values, new URL(frame.url).origin, token]}))[0]?.result;
  } finally { clearTimeout(timer); domRoutes.delete(token); }
}

// Runs in an isolated extension world. Arguments are data; never eval/code.
function pageAction(action, params, expectedOrigin, documentToken) {
  if (location.origin !== expectedOrigin) throw new Error('Page changed site.');
  if (documentToken && globalThis.__bdDomRoutes?.get(documentToken)?.url !== location.href) throw new Error('Document changed.');
  const active = () => {
    let element = document.activeElement;
    while (element?.shadowRoot?.activeElement) element = element.shadowRoot.activeElement;
    return element;
  };
  const finite = x => typeof x === 'number' && Number.isFinite(x);
  const hit = (x, y) => {
    let target = document.elementFromPoint(x, y);
    // Keep hit testing working through nested open shadow roots (common in SPAs).
    while (target?.shadowRoot) {
      const inner = target.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === target) break;
      target = inner;
    }
    return target;
  };
  // The elements a snapshot numbers (`i`) and a target's `element` picks: the same
  // query in the same document gives the same order.
  const candidates = () => [...document.querySelectorAll('a[href],button,input:not([type="hidden"]),textarea,select,summary,label,' +
    '[role="button"],[role="link"],[role="checkbox"],[role="radio"],[role="tab"],[role="menuitem"],[role="option"],[role="combobox"],' +
    '[role="switch"],[contenteditable="true"],[contenteditable=""],[tabindex]:not([tabindex="-1"])')];
  const clean = text => (text || '').replace(/\s+/g, ' ').trim();
  // Never a text field's value: it may hold what was typed, a credential included.
  const nameOf = e => clean(e.getAttribute('aria-label') ||
    (e.getAttribute('aria-labelledby') || '').split(/\s+/).map(id => id && document.getElementById(id)?.innerText).filter(Boolean).join(' ') ||
    [...(e.labels || [])].map(l => l.innerText).join(' ') ||
    (e instanceof HTMLInputElement && ['submit', 'button', 'reset'].includes(e.type) ? e.value : '') ||
    (e instanceof HTMLSelectElement || e instanceof HTMLTextAreaElement ? '' : e.innerText) ||
    e.getAttribute('placeholder') || e.getAttribute('title') || e.getAttribute('alt') ||
    e.querySelector?.('img[alt]')?.getAttribute('alt') || '').slice(0, 160);
  const shown = e => e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden';
  const fits = e => action === 'select' ? e instanceof HTMLSelectElement
    : action === 'type' ? e instanceof HTMLInputElement || e instanceof HTMLTextAreaElement || e.isContentEditable || e instanceof HTMLSelectElement
    : true;
  // A label stands for its control when typing or selecting.
  const control = e => (action === 'type' || action === 'select') && e instanceof HTMLLabelElement && e.control ? e.control : e;
  const locate = () => {
    if (typeof params.selector === 'string') {
      const e = document.querySelector(params.selector);
      return e && control(e);
    }
    if (Number.isInteger(params.element)) {
      const e = candidates()[params.element];
      return e && control(e);
    }
    if (typeof params.name === 'string' && params.name.trim()) {
      const wanted = clean(params.name).toLowerCase();
      const all = candidates().map(e => [control(e), nameOf(e).toLowerCase()]).filter(([e]) => fits(e));
      const ranked = [n => n === wanted, n => n.startsWith(wanted), n => n.includes(wanted)];
      for (const test of ranked) {
        const found = all.filter(([e, n]) => test(n));
        const pick = found.find(([e]) => shown(e)) || found[0];
        if (pick) return pick[0];
      }
    }
    return null;
  };
  const optionLabel = o => clean(o.label || o.text);
  // A native <select> ignores synthetic keys: set the option and report the change like a user would.
  const choose = (e, option) => {
    if (!option || option.disabled) throw new Error('No such option.');
    if (option.selected && !e.multiple) return {ok: true, value: option.value, label: optionLabel(option)};
    if (e.multiple) option.selected = true; else e.selectedIndex = option.index;
    e.dispatchEvent(new Event('input', {bubbles: true, composed: true}));
    e.dispatchEvent(new Event('change', {bubbles: true}));
    return {ok: true, value: option.value, label: optionLabel(option)};
  };
  if (action === 'locate') return {found: !!locate()};
  if (action === 'snapshot') {
    const limit = Number.isInteger(params.limit) ? Math.max(0, Math.min(400, params.limit)) : 400;
    const elements = [];
    candidates().forEach((e, i) => {
      if (elements.length >= limit || !shown(e)) return;
      const r = e.getBoundingClientRect();
      if (params.visible === true && (r.bottom < 0 || r.right < 0 || r.top > innerHeight || r.left > innerWidth)) return;
      const item = {i, tag: e.tagName.toLowerCase(), name: nameOf(e),
        rect: {x: Math.round(r.x), y: Math.round(r.y), width: Math.round(r.width), height: Math.round(r.height)}};
      if (e.getAttribute('role')) item.role = e.getAttribute('role');
      if (e.id) item.id = e.id.slice(0, 120);
      if (e.getAttribute('type')) item.type = e.getAttribute('type');
      if (e.disabled) item.disabled = true;
      if (e instanceof HTMLInputElement && ['checkbox', 'radio'].includes(e.type)) item.checked = e.checked;
      if (e instanceof HTMLSelectElement) {
        item.value = e.value;
        item.options = [...e.options].slice(0, 40).map(o => ({value: o.value, label: optionLabel(o).slice(0, 80),
          ...(o.selected ? {selected: true} : {}), ...(o.disabled ? {disabled: true} : {})}));
        if (e.options.length > 40) item.more_options = e.options.length - 40;
      }
      elements.push(item);
    });
    return {title: document.title, url: location.href,
      text: params.text === false ? '' : (document.body?.innerText || '').slice(0, 100000), elements};
  }
  if (action === 'select') {
    const e = locate();
    if (!e) throw new Error('Element not found.');
    if (!(e instanceof HTMLSelectElement)) throw new Error('Not a select element.');
    if (e.disabled) throw new Error('This field cannot be edited.');
    const options = [...e.options];
    let option;
    if (Number.isInteger(params.index)) option = options[params.index];
    else if (typeof params.value === 'string') option = options.find(o => o.value === params.value);
    else if (typeof params.label === 'string') {
      const wanted = clean(params.label).toLowerCase();
      option = options.find(o => optionLabel(o).toLowerCase() === wanted) ||
        options.find(o => optionLabel(o).toLowerCase().startsWith(wanted)) ||
        options.find(o => optionLabel(o).toLowerCase().includes(wanted));
    }
    e.scrollIntoView({block: 'center'});
    e.focus();
    const result = choose(e, option);
    focusRing();
    return result;
  }
  const targeted = typeof params.selector === 'string' || typeof params.name === 'string' || Number.isInteger(params.element);
  if (action === 'scroll') {
    if (finite(params.deltaX) && finite(params.deltaY) && finite(params.x) && finite(params.y)) {
      const target = hit(params.x, params.y);
      const modifiers = params.modifiers || 0;
      const wheel = new WheelEvent('wheel', {bubbles: true, cancelable: true, composed: true, view: window,
        clientX: params.x, clientY: params.y, deltaX: params.deltaX, deltaY: params.deltaY,
        altKey: !!(modifiers & 1), ctrlKey: !!(modifiers & 2), metaKey: !!(modifiers & 4), shiftKey: !!(modifiers & 8)});
      const allowed = (target || document).dispatchEvent(wheel);
      if (allowed) {
        let scroller = target;
        while (scroller && scroller !== document.documentElement) {
          const style = getComputedStyle(scroller);
          const canX = params.deltaX < 0 ? scroller.scrollLeft > 0 : scroller.scrollLeft + scroller.clientWidth < scroller.scrollWidth;
          const canY = params.deltaY < 0 ? scroller.scrollTop > 0 : scroller.scrollTop + scroller.clientHeight < scroller.scrollHeight;
          if ((params.deltaX && canX && /(auto|scroll|overlay)/.test(style.overflowX)) ||
              (params.deltaY && canY && /(auto|scroll|overlay)/.test(style.overflowY))) break;
          scroller = scroller.parentElement || scroller.getRootNode()?.host || null;
        }
        (scroller && scroller !== document.documentElement ? scroller : window).scrollBy(params.deltaX, params.deltaY);
      }
    } else {
      if (!finite(params.x) || !finite(params.y)) throw new Error('Expected scroll offsets.');
      window.scrollBy(params.x, params.y);
    }
  } else if (action === 'pointerMove') {
    if (!finite(params.x) || !finite(params.y)) throw new Error('Expected pointer coordinates.');
    const target = hit(params.x, params.y);
    const previous = globalThis.__bdHoverTarget;
    const dispatch = (element, type, relatedTarget, bubbles = true) => {
      if (!element) return;
      const init = {bubbles, cancelable: true, composed: true, view: window,
        clientX: params.x, clientY: params.y, button: -1, buttons: 0, relatedTarget};
      element.dispatchEvent(type.startsWith('pointer') && typeof PointerEvent === 'function'
        ? new PointerEvent(type, {...init, pointerId: 1, pointerType: 'mouse', isPrimary: true})
        : new MouseEvent(type, init));
    };
    if (target !== previous) {
      for (const type of ['pointerout', 'mouseout', 'pointerleave', 'mouseleave']) dispatch(previous, type, target, !type.endsWith('leave'));
      for (const type of ['pointerover', 'mouseover', 'pointerenter', 'mouseenter']) dispatch(target, type, previous, !type.endsWith('enter'));
      globalThis.__bdHoverTarget = target;
    }
    if (target) {
      const init = {bubbles: true, cancelable: true, composed: true, view: window,
        clientX: params.x, clientY: params.y, button: -1, buttons: 0};
      if (typeof PointerEvent === 'function') target.dispatchEvent(new PointerEvent('pointermove', {
        ...init, pointerId: 1, pointerType: 'mouse', isPrimary: true}));
      target.dispatchEvent(new MouseEvent('mousemove', init));
    }
  } else if (action === 'click') {
    const button = Number.isInteger(params.button) && params.button >= 0 && params.button <= 2 ? params.button : 0;
    const mask = button === 0 ? 1 : button === 1 ? 4 : 2;
    let target = targeted ? locate()
      : finite(params.x) && finite(params.y) ? hit(params.x, params.y) : null;
    if (!target) throw new Error('Element not found.');
    if (targeted) target.scrollIntoView({block: 'center', inline: 'center'});
    const rect = target.getBoundingClientRect();
    const start = {x: !targeted && finite(params.x) ? params.x : rect.left + rect.width / 2,
      y: !targeted && finite(params.y) ? params.y : rect.top + rect.height / 2};
    const path = !targeted && Array.isArray(params.path) ? params.path.filter(p => finite(p?.x) && finite(p?.y)).slice(0, 128) : [];
    const end = path.at(-1) || start;
    // A drag selects text; a press and release a few pixels apart is still a click
    // (a live view's picture is scaled, so one pixel there is several here).
    const dragged = Math.hypot(end.x - start.x, end.y - start.y) > 6;
    const clickCount = Number.isInteger(params.clickCount) ? Math.max(1, Math.min(3, params.clickCount)) : 1;
    const modifiers = params.modifiers || 0;
    const selectWord = () => {
      const position = document.caretPositionFromPoint?.(end.x, end.y);
      const range = position ? null : document.caretRangeFromPoint?.(end.x, end.y);
      const node = position?.offsetNode || range?.startContainer;
      const offset = position?.offset ?? range?.startOffset;
      const field = node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement ? node : null;
      const text = field ? field.value : node?.nodeType === Node.TEXT_NODE ? node.data : null;
      if (typeof text !== 'string' || !Number.isInteger(offset)) return;
      const words = typeof Intl.Segmenter === 'function'
        ? [...new Intl.Segmenter(undefined, {granularity: 'word'}).segment(text)].filter(part => part.isWordLike)
        : [];
      const word = words.find(part => offset >= part.index && offset <= part.index + part.segment.length);
      if (!word) return;
      const from = word.index, to = from + word.segment.length;
      if (field) { field.focus(); field.setSelectionRange(from, to); }
      else {
        const selection = window.getSelection();
        if (selection?.setBaseAndExtent) selection.setBaseAndExtent(node, from, node, to);
        else if (selection) {
          const wordRange = document.createRange();
          wordRange.setStart(node, from); wordRange.setEnd(node, to);
          selection.removeAllRanges(); selection.addRange(wordRange);
        }
      }
    };
    const event = (type, point, buttons, detail = 0) => {
      // A located element gets the events even under an overlay, like Playwright's force click.
      const current = (targeted ? null : hit(point.x, point.y)) || target;
      const init = {bubbles: true, cancelable: true, composed: true, view: window, detail,
        screenX: point.x + window.screenX, screenY: point.y + window.screenY,
        clientX: point.x, clientY: point.y, button, buttons,
        altKey: !!(modifiers & 1), ctrlKey: !!(modifiers & 2), metaKey: !!(modifiers & 4), shiftKey: !!(modifiers & 8)};
      if (type.startsWith('pointer') && typeof PointerEvent === 'function') {
        current.dispatchEvent(new PointerEvent(type, {...init, pointerId: 1, pointerType: 'mouse', isPrimary: true}));
      } else current.dispatchEvent(new MouseEvent(type, init));
      return current;
    };
    if (button === 0 && (!dragged || target.matches('input,textarea,[contenteditable="true"]'))) target.focus();
    event('pointerover', start, 0);
    event('mouseover', start, 0);
    event('pointerdown', start, mask, 1);
    const pressed = event('mousedown', start, mask, 1);
    for (const point of path) {
      event('pointermove', point, mask);
      event('mousemove', point, mask, 0);
    }
    event('pointerup', end, 0);
    const released = event('mouseup', end, 0);
    // Like a browser: the click goes to the nearest element that both the press
    // and the release were on (through shadow roots), however far apart they were.
    const parentOf = node => node.parentNode instanceof ShadowRoot ? node.parentNode.host : node.parentElement;
    const ancestors = new Set();
    for (let node = pressed; node; node = parentOf(node)) ancestors.add(node);
    let common = released;
    while (common && !ancestors.has(common)) common = parentOf(common);
    target = common || released;
    if (button === 0 && dragged) {
      // Synthetic mouse events cannot ask Firefox to select text. Create the
      // equivalent DOM selection at the drag endpoints for normal page text.
      const caret = (point) => {
        const position = document.caretPositionFromPoint?.(point.x, point.y);
        if (position) return {node: position.offsetNode, offset: position.offset};
        const range = document.caretRangeFromPoint?.(point.x, point.y);
        return range ? {node: range.startContainer, offset: range.startOffset} : null;
      };
      const first = caret(start), last = caret(end), selection = window.getSelection();
      if (first && last && (first.node instanceof HTMLInputElement || first.node instanceof HTMLTextAreaElement)) {
        const field = first.node;
        if (field === last.node && typeof field.setSelectionRange === 'function') {
          field.focus();
          field.setSelectionRange(first.offset, last.offset);
        }
      } else if (first && last && selection) {
        selection.removeAllRanges();
        if (selection.setBaseAndExtent) selection.setBaseAndExtent(first.node, first.offset, last.node, last.offset);
        else { selection.collapse(first.node, first.offset); selection.extend(last.node, last.offset); }
      }
    }
    if (button === 0) {
      for (let count = 1; count <= (dragged ? 1 : clickCount); count++) {
        if (count > 1) {
          event('pointerdown', end, mask, 1);
          event('mousedown', end, mask, count);
          event('pointerup', end, 0, 1);
          event('mouseup', end, 0, count);
        }
        target.dispatchEvent(new MouseEvent('click', {
          bubbles: true, cancelable: true, composed: true, view: window, detail: count,
          screenX: end.x + window.screenX, screenY: end.y + window.screenY,
          clientX: end.x, clientY: end.y, button: 0, buttons: 0,
          altKey: !!(modifiers & 1), ctrlKey: !!(modifiers & 2), metaKey: !!(modifiers & 4), shiftKey: !!(modifiers & 8),
        }));
        if (count === 2) target.dispatchEvent(new MouseEvent('dblclick', {
          bubbles: true, cancelable: true, composed: true, view: window, detail: 2,
          clientX: end.x, clientY: end.y, button: 0, buttons: 0,
        }));
      }
      if (clickCount >= 2 && !dragged) selectWord();
    } else if (button === 1 && !dragged) target.dispatchEvent(new MouseEvent('auxclick', {
      bubbles: true, cancelable: true, composed: true, view: window, detail: clickCount,
      clientX: end.x, clientY: end.y, button: 1, buttons: 0,
    }));
    else if (button === 2 && !dragged) {
      target.dispatchEvent(new MouseEvent('contextmenu', {
        bubbles: true, cancelable: true, composed: true, view: window, detail: 1,
        screenX: end.x + window.screenX, screenY: end.y + window.screenY,
        clientX: end.x, clientY: end.y, button: 2, buttons: 0,
        altKey: !!(modifiers & 1), ctrlKey: !!(modifiers & 2), metaKey: !!(modifiers & 4), shiftKey: !!(modifiers & 8),
      }));
      target.dispatchEvent(new MouseEvent('auxclick', {
        bubbles: true, cancelable: true, composed: true, view: window, detail: clickCount,
        clientX: end.x, clientY: end.y, button: 2, buttons: 0,
      }));
    }
  } else if (action === 'type') {
    const e = targeted ? locate() : active();
    if (targeted && !e) throw new Error('Element not found.');
    if (!e || typeof params.text !== 'string') throw new Error('Expected a field and text.');
    if (e.disabled || e.readOnly) throw new Error('This field cannot be edited.');
    if (targeted) e.scrollIntoView({block: 'center'});
    e.focus();
    if (e instanceof HTMLSelectElement) {
      // Typing into a focused <select> picks the first option it starts.
      const wanted = clean(params.text).toLowerCase();
      const options = [...e.options].filter(o => !o.disabled);
      choose(e, options.find(o => optionLabel(o).toLowerCase().startsWith(wanted)) ||
        options.find(o => optionLabel(o).toLowerCase().includes(wanted)));
      focusRing();
      return {ok: true, value: e.value};
    }
    if (!e.dispatchEvent(new InputEvent('beforeinput', {bubbles: true, composed: true, cancelable: true, inputType: 'insertText', data: params.text}))) return {ok: true};
    if (e.isContentEditable) {
      document.execCommand('insertText', false, params.text);
    } else {
      const proto = e instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
      if (!setter) throw new Error('Not a text field.');
      const value = e.value;
      let start = e.selectionStart;
      let end = e.selectionEnd;
      if (!Number.isInteger(start) || !Number.isInteger(end)) start = end = value.length;
      setter.call(e, value.slice(0, start) + params.text + value.slice(end));
      try { e.setSelectionRange(start + params.text.length, start + params.text.length); } catch {}
      e.dispatchEvent(new InputEvent('input', {bubbles: true, composed: true, inputType: 'insertText', data: params.text}));
    }
  } else if (action === 'key') {
    const e = active() || document.body;
    const m = params.modifiers || {};
    const init = {key: params.key, bubbles: true, composed: true, cancelable: true,
      ctrlKey: !!m.ctrl, metaKey: !!m.meta, altKey: !!m.alt, shiftKey: !!m.shift};
    const accepted = e.dispatchEvent(new KeyboardEvent('keydown', init));
    try {
      if (!accepted) return {ok: true};
      if (e instanceof HTMLSelectElement && !e.multiple && ['ArrowDown', 'ArrowUp', 'Home', 'End', 'PageDown', 'PageUp'].includes(params.key)) {
        const options = [...e.options].filter(o => !o.disabled);
        const at = options.findIndex(o => o.index === e.selectedIndex);
        const next = params.key === 'Home' ? 0 : params.key === 'End' ? options.length - 1
          : Math.max(0, Math.min(options.length - 1, at + (['ArrowDown', 'PageDown'].includes(params.key) ? 1 : -1)));
        if (options[next] && next !== at) choose(e, options[next]);
      } else if (params.key === 'Tab') {
        const fields = [];
        const walk = root => {
          for (const field of root.querySelectorAll('*')) {
            if (field.tabIndex >= 0 && !field.matches(':disabled') && !field.closest('[inert]') &&
                field.getClientRects().length && getComputedStyle(field).visibility === 'visible') fields.push(field);
            if (field.shadowRoot) walk(field.shadowRoot);
          }
        };
        walk(document);
        fields.sort((a, b) => (a.tabIndex || Infinity) - (b.tabIndex || Infinity));
        const index = fields.indexOf(e), step = m.shift ? -1 : 1;
        fields[(index < 0 ? (m.shift ? fields.length - 1 : 0) : index + step + fields.length) % fields.length]?.focus();
      } else if (params.key === 'Enter' && e instanceof HTMLTextAreaElement && !m.ctrl && !m.meta) {
        pageAction('type', {text: '\n'}, expectedOrigin);
      } else if (params.key === 'Enter' && e?.matches('button,a[href],input[type="submit"],input[type="button"]')) {
        e.click();
      } else if (params.key === 'Enter' && e?.form && !e.isContentEditable) {
        e.form.requestSubmit();
      } else if (params.key === ' ' && e?.matches('button,input[type="checkbox"],input[type="radio"]')) {
        e.click();
      } else if (params.key === 'Escape') {
        const dialog = e?.closest('dialog[open]');
        if (dialog && dialog.dispatchEvent(new Event('cancel', {cancelable: true}))) dialog.close();
      } else if (e?.isContentEditable) {
        const command = (m.ctrl || m.meta) && params.key.toLowerCase() === 'a' ? 'selectAll'
          : params.key === 'Backspace' ? 'delete' : params.key === 'Delete' ? 'forwardDelete'
          : params.key === 'Enter' ? 'insertParagraph' : null;
        if (command) document.execCommand(command);
        else if (['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'].includes(params.key)) {
          const backward = ['ArrowLeft', 'ArrowUp', 'Home'].includes(params.key);
          const granularity = ['Home', 'End'].includes(params.key) ? 'lineboundary'
            : ['ArrowUp', 'ArrowDown'].includes(params.key) ? 'line' : m.ctrl || m.meta ? 'word' : 'character';
          window.getSelection()?.modify(m.shift ? 'extend' : 'move', backward ? 'backward' : 'forward', granularity);
        }
      } else if ((e instanceof HTMLInputElement || e instanceof HTMLTextAreaElement) &&
          Number.isInteger(e.selectionStart) && !e.disabled) {
        const value = e.value, start = e.selectionStart, end = e.selectionEnd;
        const shortcut = m.ctrl || m.meta;
        if (shortcut && params.key.toLowerCase() === 'a') e.setSelectionRange(0, value.length);
        else if (['Backspace', 'Delete'].includes(params.key) && !e.readOnly) {
          let from = start, to = end;
          if (from === to) {
            if (params.key === 'Backspace') from = shortcut ? 0 : Math.max(0, from - (/[\uDC00-\uDFFF]/.test(value[from - 1] || '') ? 2 : 1));
            else to = shortcut ? value.length : Math.min(value.length, to + (/[\uD800-\uDBFF]/.test(value[to] || '') ? 2 : 1));
          }
          const inputType = params.key === 'Backspace' ? 'deleteContentBackward' : 'deleteContentForward';
          if (e.dispatchEvent(new InputEvent('beforeinput', {bubbles: true, composed: true, cancelable: true, inputType}))) {
            const proto = e instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
            Object.getOwnPropertyDescriptor(proto, 'value').set.call(e, value.slice(0, from) + value.slice(to));
            e.setSelectionRange(from, from);
            e.dispatchEvent(new InputEvent('input', {bubbles: true, composed: true, inputType}));
          }
        } else if (['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(params.key)) {
          const backward = params.key === 'ArrowLeft' || params.key === 'Home';
          const focus = e.selectionDirection === 'backward' ? start : end;
          let next = params.key === 'Home' ? 0 : params.key === 'End' ? value.length
            : !m.shift && start !== end ? (backward ? start : end)
            : Math.max(0, Math.min(value.length, focus + (backward ? -1 : 1)));
          if (shortcut && params.key.startsWith('Arrow')) next = backward ? 0 : value.length;
          const anchor = m.shift ? (e.selectionDirection === 'backward' ? end : start) : next;
          e.setSelectionRange(Math.min(anchor, next), Math.max(anchor, next), next < anchor ? 'backward' : 'forward');
        }
      }
    } finally { e.dispatchEvent(new KeyboardEvent('keyup', init)); }
  } else throw new Error('Unsupported page action.');
  if (['click', 'key', 'type'].includes(action)) focusRing();
  return {ok: true};

  // A Firefox window in the background draws no focus outline and no caret, so a
  // view could not tell where focus is. Our own ring, once per document: it follows
  // the focused element and hides while the window itself has focus (the page's
  // own styles show then). Closed shadow root, no pointer events, on top.
  function focusRing() {
    if (globalThis.__bdFocusRing) return globalThis.__bdFocusRing.update();
    const host = document.createElement('bd-focus-ring');
    const root = host.attachShadow({mode: 'closed'});
    const ring = document.createElement('div');
    ring.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;display:none;box-sizing:border-box;' +
      'border:2px solid #3b82f6;border-radius:4px;box-shadow:0 0 0 3px rgba(59,130,246,.35);transition:all .08s ease-out';
    root.append(ring);
    host.style.cssText = 'all:initial;position:fixed;top:0;left:0;width:0;height:0;pointer-events:none;z-index:2147483647';
    let frame = 0;
    const place = () => {
      frame = 0;
      if (!host.isConnected) document.documentElement.append(host);
      const el = active();
      const rect = el && el !== document.body && el !== document.documentElement && !document.hasFocus() ? el.getBoundingClientRect() : null;
      if (!rect || (!rect.width && !rect.height)) { ring.style.display = 'none'; return; }
      Object.assign(ring.style, {display: 'block', left: `${rect.left - 3}px`, top: `${rect.top - 3}px`,
        width: `${rect.width + 6}px`, height: `${rect.height + 6}px`});
    };
    const update = () => { if (!frame) frame = requestAnimationFrame(place); };
    for (const type of ['focusin', 'focusout', 'scroll', 'input']) addEventListener(type, update, true);
    for (const type of ['resize', 'focus', 'blur']) addEventListener(type, update);
    globalThis.__bdFocusRing = {update};
    place();
  }
}

// The vault login fill of src/autofill.rs (FILL with GUARD), run in the tab's
// isolated world: the same fields as in a daemon's own sessions.
// Only in a frame still at an address the daemon checked (`urls`).
const fillLogin = (c, urls) => {
  const rbwTargets = globalThis.rbwFillTargets;
  delete globalThis.rbwFillTargets;
  if (!urls.includes(location.href)) return null;
  const inputs = [], areas = [];
  const walk = (root) => root.querySelectorAll("*").forEach((el) => {
    if (el.tagName === "INPUT") inputs.push(el);
    if (el.tagName === "TEXTAREA") areas.push(el);
    if (el.shadowRoot) walk(el.shadowRoot);
  });
  walk(document);
  const type = (el) => (el.getAttribute("type") || "").toLowerCase();
  const shown = (el) => {
    if (el.disabled || el.readOnly || el.closest('[aria-hidden="true"], [inert]')) return false;
    const r = el.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) return false;
    const s = getComputedStyle(el);
    return s.visibility !== "hidden" && s.display !== "none" && Number(s.opacity) > 0;
  };
  const textTypes = new Set(["", "text", "email", "tel", "number", "url"]);
  const visible = inputs.filter(shown);
  const texty = visible.filter((el) => textTypes.has(type(el)));
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
  const areaSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set;
  const used = new Set();
  const guard = (el, css) => {
  el.setAttribute("data-bd-secret", "");
  const root = el.getRootNode();
  const sheets = root.adoptedStyleSheets;
  try {
    if (sheets.some((s) => s.cssRules[0] && s.cssRules[0].selectorText === "[data-bd-secret]")) return;
    const s = new CSSStyleSheet();
    s.replaceSync(css);
    root.adoptedStyleSheets = [...sheets, s];
  } catch (e) {
    const st = document.createElement("style");
    st.textContent = css;
    (root.head || root).appendChild(st);
  }
};
  const put = (el, v, mask = true) => {
    if (mask) guard(el, c.css);
    used.add(el);
    el.focus();
    (el.tagName === "TEXTAREA" ? areaSetter : setter).call(el, v);
    el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true, inputType: "insertReplacementText", data: v }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };
  const filled = [];
  // Which inputs are the login's own: rbw's rules (fill-targets.js). Several
  // password fields leave no choice, so nothing is filled.
  let t;
  try { t = rbwTargets.loginTargets(visible); } catch { return { filled }; }
  let otp = c.totp && t.otp ? [t.otp] : [];
  if (c.totp && !otp.length) {
    const boxes = texty.filter((el) => el.maxLength === 1);
    if (boxes.length === c.totp.length) otp = boxes;
  }
  if (c.password && t.password) {
    if (c.username && t.user) { put(t.user, c.username, false); filled.push("username"); }
    put(t.password, c.password);
    filled.push("password");
  } else if (c.username && !otp.length && t.user) {
    put(t.user, c.username, false);
    filled.push("username");
  }
  if (otp.length === 1) put(otp[0], c.totp, c.maskTotp === true);
  else otp.forEach((el, i) => put(el, c.totp[i], c.maskTotp === true));
  if (otp.length) filled.push("totp");
  // Custom fields (text ones only; hidden, boolean and linked never come here), as
  // rbw's extension: an input whose id or name is the field's name, else one not
  // yet filled whose id, name, autocomplete, aria-label, placeholder or label
  // text matches it.
  const norm = (t) => String(t || "").toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
  const labelText = (el) => {
    const ids = el.getAttribute("aria-labelledby");
    if (ids) return ids.split(/\s+/).map((i) => el.getRootNode().getElementById?.(i)?.textContent).filter(Boolean).join(" ");
    if (el.labels?.length) return [...el.labels].map((l) => l.textContent).join(" ");
    return "";
  };
  const keys = (el) => [el.id, el.name, el.getAttribute("autocomplete"), el.getAttribute("aria-label"), el.getAttribute("placeholder"), labelText(el)].map(norm).filter(Boolean);
  const targets = [...texty, ...areas.filter(shown)];
  let customs = 0;
  for (const f of c.custom || []) {
    if (!f.name || !f.value) continue;
    const el = targets.find((e) => e.id === f.name || e.name === f.name)
      || targets.find((e) => !used.has(e) && keys(e).includes(norm(f.name)));
    if (el) { put(el, f.value, false); customs++; }
  }
  if (customs) filled.push("custom");
  return { filled };
};

async function execute(command) {
  const grant = await grantFor(command);
  const {tab, action} = command;
  let {params} = command;
  if (action === 'suggest') return addressSuggestions(params.query);
  // Read only, like a screenshot: the page's text or HTML, or a PDF (Chromium).
  if (action === 'content') return tabContent.get(tab, params.kind);
  if (action === 'pdf') return tabContent.get(tab, 'pdf');
  if (action === 'screenshot' && params.censor !== undefined && params.censor !== null) return censoredScreenshot(command);
  if (action === 'publicAudio') {
    if (!command.public_grant || !sharing.audio) throw new Error('Audio sharing is disabled.');
    let state = mediaAudio.get(tab);
    if (!state?.channels.has('public')) { await startTabAudio(tab, 'public'); state = mediaAudio.get(tab); }
    state.publicUntil = Date.now() + 10000;
    const since = Number.isSafeInteger(params.since) ? params.since : 0;
    const chunks = (state.publicRing || []).filter(c => c.seq > since);
    return {chunks, cursor: state.publicSeq || 0, generation: state.publicGeneration ||= crypto.randomUUID()};
  }
  if (action === 'publicInput') {
    const allowed = ['click', 'scroll', 'key', 'text'];
    if (!command.public_grant || !allowed.includes(params.type)) throw new Error('Invalid public input.');
    let actual = params.type === 'text' ? 'type' : params.type;
    let values = {...params};
    if (params.type === 'click' || params.type === 'scroll') {
      let width, height;
      if (chromium) {
        const m = (await cdp(tab, 'Page.getLayoutMetrics')).cssVisualViewport;
        width = m.clientWidth; height = m.clientHeight;
      } else {
        const t = await api.tabs.get(tab); width = t.width; height = t.height;
      }
      values.x = Math.max(0, Math.min(1, params.x)) * width;
      values.y = Math.max(0, Math.min(1, params.y)) * height;
      if (params.type === 'scroll') {
        if (chromium) return cdp(tab, 'Input.dispatchMouseEvent', {type: 'mouseWheel', x: values.x, y: values.y,
          deltaX: Math.max(-3000, Math.min(3000, params.dx)), deltaY: Math.max(-3000, Math.min(3000, params.dy))});
        values = {x: params.dx, y: params.dy};
      }
    }
    await grantFor(command);
    return execute({...command, action: actual, params: values});
  }
  // Firefox draws a zoomed page (Ctrl++, a site's remembered zoom) into the
  // capture at its zoom, so a view's points are that many times the page's own.
  if (!chromium && ['click', 'move', 'pointerMove', 'scroll'].includes(action) && !params.selector) {
    params = await unzoomPoint(tab, params);
  }
  // Snapshots, select and name/element/frame targets are DOM work in every browser;
  // the companion only knows points and top-document selectors.
  if (action === 'snapshot' || action === 'select' ||
      ['click', 'type'].includes(action) && (typeof params.name === 'string' || Number.isInteger(params.element) || params.frame !== undefined)) {
    return domAction(tab, action, params, grant);
  }
  if (!chromium && nativeReady && ['screenshot', 'click', 'move', 'type', 'key', 'scroll', 'evaluate'].includes(action)) {
    return nativeRequest({tab, action, params});
  }
  if (action === 'evaluate') {
    throw new ShimError(chromium ? 'evaluate is for Firefox with its native companion; on Chromium use cdp Runtime.evaluate.'
      : 'evaluate needs the Firefox native companion, which is not running for this browser (not installed, or Firefox was not started for it). Clicks, typing and select work without it.');
  }
  // Vault logins (picked in a live view, sent by the daemon): the frames first, so it
  // can keep to the entry's sites; then the fill, in those frames if still there.
  // Chromium: through the debugger (no host permission needed), in an isolated world per frame.
  // A tab's login for an agent's tools (sent by the daemon only, never through the
  // command route): the cookies the browser sends to the tab's address and the given
  // ones, and with params.storage the top document's local and session storage.
  if (action === 'authExport') {
    const current = await api.tabs.get(tab);
    const web = (u) => { try { return ['http:', 'https:'].includes(new URL(u).protocol); } catch { return false; } };
    const urls = [current.url, ...(Array.isArray(params.urls) ? params.urls : [])].filter(u => typeof u === 'string' && web(u)).slice(0, 20);
    if (!urls.length || urls[0] !== current.url) throw new Error('The tab has no web address.');
    let cookies;
    if (chromium) {
      cookies = (await cdp(tab, 'Network.getCookies', {urls})).cookies.map(c => ({name: c.name, value: c.value, domain: c.domain,
        path: c.path, expires: c.expires > 0 ? c.expires : null, http_only: !!c.httpOnly, secure: !!c.secure, same_site: c.sameSite || null}));
    } else {
      const seen = new Map();
      for (const url of urls) {
        for (const c of await api.cookies.getAll({url, firstPartyDomain: null, partitionKey: {}})) {
          seen.set(`${c.domain}|${c.path}|${c.name}|${JSON.stringify(c.partitionKey || null)}`, {name: c.name, value: c.value, domain: c.hostOnly ? c.domain : `.${c.domain.replace(/^\./, '')}`,
            path: c.path, expires: c.expirationDate || null, http_only: !!c.httpOnly, secure: !!c.secure, same_site: c.sameSite || null});
        }
      }
      cookies = [...seen.values()];
    }
    let local_storage = {}, session_storage = {};
    if (params.storage === true) {
      const read = () => { const r = (s) => { try { return Object.fromEntries(Object.entries(s)); } catch { return {}; } }; return {local: r(localStorage), session: r(sessionStorage)}; };
      const [top] = await api.scripting.executeScript({target: {tabId: tab, frameIds: [0]}, func: read});
      local_storage = top?.result?.local || {}; session_storage = top?.result?.session || {};
    }
    return {cookies, local_storage, session_storage};
  }
  if (action === 'frames') {
    if (chromium) {
      const out = [];
      const walk = node => { out.push({frame: node.frame.id, url: node.frame.url}); (node.childFrames || []).forEach(walk); };
      walk((await cdp(tab, 'Page.getFrameTree')).frameTree);
      return out;
    }
    const found = await api.scripting.executeScript({target: {tabId: tab, allFrames: true}, func: () => location.href});
    return found.map(f => ({frame: f.frameId, url: f.result}));
  }
  if (action === 'fill') {
    const frames = (Array.isArray(params.frames) ? params.frames : [])
      .filter(f => (chromium ? typeof f?.frame === 'string' : Number.isSafeInteger(f?.frame)) && typeof f.url === 'string');
    if (!frames.length) return {filled: []};
    const creds = {css: String(params.css || ''), username: params.username ?? null, password: params.password ?? null, totp: params.totp ?? null, maskTotp: params.maskTotp === true, custom: Array.isArray(params.custom) ? params.custom.filter(f => typeof f?.name === 'string' && typeof f?.value === 'string') : []};
    const urls = frames.map(f => f.url);
    if (chromium) {
      const filled = new Set();
      for (const {frame} of frames) {
        const world = await cdp(tab, 'Page.createIsolatedWorld', {frameId: frame, worldName: 'browser-daemon-fill'});
        const r = await cdp(tab, 'Runtime.evaluate', {expression: `${await vendoredSource('fill-targets.js')}\n(${fillLogin})(${JSON.stringify(creds)}, ${JSON.stringify(urls)})`, contextId: world.executionContextId, returnByValue: true});
        (r.result?.value?.filled || []).forEach(f => filled.add(f));
      }
      return {filled: [...filled]};
    }
    await api.scripting.executeScript({target: {tabId: tab, frameIds: frames.map(f => f.frame)}, files: ['fill-targets.js']});
    const done = await api.scripting.executeScript({
      target: {tabId: tab, frameIds: frames.map(f => f.frame)},
      func: fillLogin,
      args: [creds, urls],
    });
    return {filled: [...new Set(done.flatMap(d => d.result?.filled || []))]};
  }
  if (action === 'screenshot') {
    if (chromium) {
      const metrics = await cdp(tab, 'Page.getLayoutMetrics');
      return {data: (await cdp(tab, 'Page.captureScreenshot', {format: 'jpeg', quality: 65})).data,
        format: 'jpeg', width: metrics.cssVisualViewport?.clientWidth, height: metrics.cssVisualViewport?.clientHeight};
    }
    const data = await api.tabs.captureTab(tab, {format: 'jpeg', quality: 65});
    const currentTab = await api.tabs.get(tab);
    return {data: data.split(',')[1], format: 'jpeg', width: currentTab.width, height: currentTab.height};
  }
  if (action === 'navigate') {
    if (!safeURL(params.url)) throw new ShimError('Local services and daemon pages cannot be opened remotely.');
    await api.tabs.update(tab, {url: params.url});
    return {ok: true};
  } else if (action === 'open' || action === 'open-tab') {
    // A controller opens a tab next to the one it controls; it is shared with control.
    return openTab({...params, agent: action === 'open' && params.agent === true}, (await api.tabs.get(tab)).windowId);
  } else if (action === 'reload') { await api.tabs.reload(tab); return {ok: true}; }
  else if (action === 'back') { await api.tabs.goBack(tab); return {ok: true}; }
  else if (action === 'forward') { await api.tabs.goForward(tab); return {ok: true}; }
  else if (action === 'focus') { await api.tabs.update(tab, {active: true}); return {ok: true}; }
  else if (action === 'close') { await api.tabs.remove(tab); return {ok: true}; }
  else if (action === 'move') {
    if (!Number.isSafeInteger(params.index) || params.index < 0) throw new Error('Expected a tab index.');
    await api.tabs.move(tab, {index: params.index});
    return {ok: true};
  } else if (action === 'pin') {
    if (typeof params.pinned !== 'boolean') throw new Error('Expected pinned state.');
    await api.tabs.update(tab, {pinned: params.pinned});
    return {ok: true};
  }
  else if (action === 'cdp') {
    if (!chromium) throw new Error('CDP is available only on Chromium.');
    return cdp(tab, params.method, params.params || {});
  }
  if (chromium && !hasTarget(params)) {
    if (action === 'click') {
      if (![params.x, params.y].every(Number.isFinite)) throw new Error('Expected coordinates.');
      await cdp(tab, 'Input.dispatchMouseEvent', {type: 'mousePressed', x: params.x, y: params.y, button: 'left', clickCount: 1});
      return cdp(tab, 'Input.dispatchMouseEvent', {type: 'mouseReleased', x: params.x, y: params.y, button: 'left', clickCount: 1});
    }
    if (action === 'type') {
      if (typeof params.text !== 'string') throw new Error('Expected text.');
      return cdp(tab, 'Input.insertText', {text: params.text});
    }
    if (action === 'key') {
      const keys = {Enter: 13, Tab: 9, Escape: 27, Backspace: 8, Delete: 46, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35, PageUp: 33, PageDown: 34};
      if (!Object.hasOwn(keys, params.key)) throw new Error('Unsupported key.');
      const key = {key: params.key, code: params.key, windowsVirtualKeyCode: keys[params.key]};
      await cdp(tab, 'Input.dispatchKeyEvent', {type: 'keyDown', ...key});
      return cdp(tab, 'Input.dispatchKeyEvent', {type: 'keyUp', ...key});
    }
  }
  if (!chromium || hasTarget(params)) return domAction(tab, action, params, grant);
  return (await api.scripting.executeScript({target: {tabId: tab}, func: pageAction, args: [action, params, grant.origin]}))[0]?.result;
}

// Requests of live views that are being answered, to know when their viewer left.
const relays = new Set();
// Input takes effect in the order it came, per tab. An input that hangs holds up
// the next ones for this long at most.
const INPUT_WAIT = 5000;
const inputQueues = new Map();
// Input that a slow page may get in one piece while it waits its turn: the pointer's
// newest place, and scrolling.
function mergeKind({method, params}) {
  if (method !== 'Input.dispatchMouseEvent') return null;
  if (params?.type === 'mouseMoved' && !params.buttons && (params.button || 'none') === 'none') return 'move';
  return params?.type === 'mouseWheel' ? `wheel ${params.modifiers || 0}` : null;
}
function queueInput(message, connection, currentGeneration, relay) {
  const {tab} = message;
  const queue = inputQueues.get(tab) || {tail: Promise.resolve(), last: null};
  inputQueues.set(tab, queue);
  const entry = {message, kind: mergeKind(message), state: 'waiting'};
  const before = queue.last;
  if (entry.kind && before?.state === 'waiting' && before.kind === entry.kind) {
    before.state = 'merged';
    if (entry.kind !== 'move') {
      const sum = name => (before.message.params[name] || 0) + (message.params[name] || 0);
      entry.message = {...message, params: {...message.params, deltaX: sum('deltaX'), deltaY: sum('deltaY')}};
    }
  }
  queue.last = entry;
  queue.tail = queue.tail.then(() => {
    if (currentGeneration !== generation) return;
    if (entry.state === 'merged') {
      if (socket === connection) connection.send(JSON.stringify({type: 'cdp_result', channel: message.channel, id: message.id, result: {}}));
      return;
    }
    entry.state = 'running';
    let timer;
    const late = new Promise(resolve => { timer = setTimeout(resolve, INPUT_WAIT); });
    return Promise.race([relayCdp(entry.message, connection, currentGeneration, relay), late]).finally(() => clearTimeout(timer));
  }).catch(() => {}).then(() => {
    relays.delete(relay);
    if (queue.last === entry && inputQueues.get(tab) === queue) inputQueues.delete(tab);
  });
}

// The live view's CDP socket, relayed by the daemon. Chromium answers from the
// tab's debugger; Firefox emulates the subset the view uses (see `shim`).
async function relayCdp(message, connection, currentGeneration, relay = null) {
  const queued = relay !== null;
  if (!queued) relays.add(relay = {channel: message.channel, closed: false});
  // Chromium's debugger keeps the order itself, except while files are armed first.
  if (!queued && typeof message.method === 'string' && message.method.startsWith('Input.') &&
      (!chromium || fileTabs.get(message.tab)?.channels.has(message.channel))) {
    queueInput(message, connection, currentGeneration, relay);
    return;
  }
  const {channel, tab, id, method} = message;
  const params = message.params || {};
  // A CDP client's session (Playwright via the daemon): the automation set, Chromium only.
  const automation = message.automation === true && chromium;
  const reply = value => {
    if (socket === connection && currentGeneration === generation) connection.send(JSON.stringify({type: 'cdp_result', channel, id, ...value}));
  };
  try {
    const grant = shared.get(tab);
    if (typeof channel !== 'string' || !registration || !grant || grant.paused ||
        !(NodePolicy.relayAllowed(method, params, grant.control) || (automation && grant.control && NodePolicy.automationAllowed(method, params)))) {
      throw new ShimError('Not permitted for this shared tab.');
    }
    await wakeDiscardedTab(tab, await api.tabs.get(tab));
    if (shared.get(tab) !== grant || grant.paused || !safeTab(await api.tabs.get(tab))) throw new ShimError('Tab is paused or sharing ended.');
    if (!(NodePolicy.relayAllowed(method, params, grant.control) ||
        automation && grant.control && NodePolicy.automationAllowed(method, params))) throw new ShimError('Control was revoked.');
    if ((method === 'Page.navigate' || method === 'Fetch.continueRequest') && params.url !== undefined && !safeURL(params.url)) {
      throw new ShimError('Local services and daemon pages cannot be opened remotely.');
    }
    // Its viewer may have left meanwhile: input still counts, but nothing may start
    // for it, or watch the tab in its name, that no close would ever end.
    if (relay.closed && !method.startsWith('Input.')) throw new ShimError('The viewer left.');
    if (!relay.closed) channels.set(channel, tab);
    if (fileMethods.has(method)) {
      const result = await fileCommand(tab, channel, method, params);
      if (shared.get(tab) !== grant || grant.paused || !grant.control) throw new ShimError('File sharing ended.');
      reply({result});
      return;
    }
    await armFileInput(tab, channel, method, params);
    if (automation && method === 'Fetch.enable' && fileTabs.has(tab)) {
      fileTabs.get(tab).automationFetch = true; fileTabs.get(tab).network = false;
    }
    if (method === 'Page.startAudio' || method === 'Page.stopAudio') {
      if (method === 'Page.startAudio') {
        if (!sharing.audio) throw new ShimError('Enable Share sound in the browser extension first.');
        await startTabAudio(tab, channel);
      } else stopChannelAudio(channel);
      reply({result: {}});
      return;
    }
    if (automation && !relay.closed) automations.set(channel, tab);
    if (chromium && method === 'Page.screencastFrameAck') {
      // The browser had its acknowledgement already: this one frees a slot.
      const cast = castState(tab);
      cast.inflight = Math.max(0, cast.inflight - 1);
      if (cast.pending) { const frame = cast.pending; cast.pending = null; cast.inflight++; sendEvent(tab, 'Page.screencastFrame', frame); }
      reply({result: {}});
      return;
    }
    if (method === 'Page.bringToFront') {
      // Only the tab in front of its window is painted, so following also keeps frames coming.
      if (sharing.follow) await api.tabs.update(tab, {active: true});
      reply({result: {}});
      return;
    }
    if (chromium && method === 'Page.stopScreencast' && leaveScreencast(tab, channel)) { reply({result: {}}); return; }
    const result = !chromium ? await shim(tab, channel, method, params)
      : method === 'Page.startScreencast' ? await startScreencast(tab, channel, params) : await cdp(tab, method, params);
    if (automation) leftBehind(tab, method, params, result);
    if (automation && method === 'Fetch.disable') await resumeFileNetwork(tab);
    // Never return data after local unsharing, pausing or replacement of a grant.
    if (shared.get(tab) !== grant || grant.paused) throw new Error('Sharing ended.');
    reply({result: result ?? {}});
  } catch (error) {
    // Browser/CDP errors can embed page content, input text or script source: only a
    // controlling CDP client gets them (it needs them, e.g. "Cannot find context").
    reply({error: {message: error instanceof ShimError || automation ? String(error?.message || error) : 'Action failed, or the tab is no longer shared.'}});
  } finally {
    relays.delete(relay);
  }
}
// What CDP clients set in a tab's debugger session (which the live views share), to
// undo when the last one leaves: the owner's tab then behaves as before.
const automations = new Map();
const leftovers = new Map();
function leftBehind(tab, method, params, result) {
  const left = leftovers.get(tab) || {scripts: new Set(), bindings: new Set()};
  leftovers.set(tab, left);
  if (method === 'Page.addScriptToEvaluateOnNewDocument' && result?.identifier) left.scripts.add(result.identifier);
  if (method === 'Runtime.addBinding' && params.name && params.name !== '__bdPasskey') left.bindings.add(params.name);
}
const RESETS = [
  ['Fetch.disable', {}], ['Network.setExtraHTTPHeaders', {headers: {}}], ['Network.setCacheDisabled', {cacheDisabled: false}],
  ['Network.setBlockedURLs', {urls: []}], ['Network.setBypassServiceWorker', {bypass: false}],
  ['Network.emulateNetworkConditions', {offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1}],
  ['Network.disable', {}], ['Log.disable', {}],
  ['Emulation.clearDeviceMetricsOverride', {}], ['Emulation.setEmulatedMedia', {media: '', features: []}],
  ['Emulation.setTouchEmulationEnabled', {enabled: false}], ['Emulation.setFocusEmulationEnabled', {enabled: false}],
  ['Emulation.clearGeolocationOverride', {}], ['Emulation.setUserAgentOverride', {userAgent: ''}],
  ['Emulation.setLocaleOverride', {}], ['Emulation.setTimezoneOverride', {timezoneId: ''}],
  ['Emulation.setScriptExecutionDisabled', {value: false}], ['Emulation.setCPUThrottlingRate', {rate: 1}],
  ['Page.setBypassCSP', {enabled: false}], ['Page.setInterceptFileChooserDialog', {enabled: false}],
  ['Page.setLifecycleEventsEnabled', {enabled: false}],
];
async function resetAutomation(tab) {
  const left = leftovers.get(tab);
  leftovers.delete(tab);
  if (!chromium || !attached.has(tab)) return;
  const send = (method, params) => api.debugger.sendCommand({tabId: tab}, method, params).catch(() => {});
  for (const [method, params] of RESETS) await send(method, params);
  for (const identifier of left?.scripts || []) await send('Page.removeScriptToEvaluateOnNewDocument', {identifier});
  for (const name of left?.bindings || []) await send('Runtime.removeBinding', {name});
  await resumeFileNetwork(tab).catch(() => {});
}
function closeChannel(channel) {
  for (const relay of relays) if (relay.channel === channel) relay.closed = true;
  stopChannelAudio(channel);
  stopFileChannel(channel);
  const tab = channels.get(channel);
  channels.delete(channel);
  touchAgentTab(tab);
  if (automations.delete(channel) && ![...automations.values()].includes(tab)) void resetAutomation(tab);
  stopCast(channel);
  // Stop encoding frames nobody watches.
  if (chromium && castViewers.has(tab) && !leaveScreencast(tab, channel) && attached.has(tab)) {
    api.debugger.sendCommand({tabId: tab}, 'Page.stopScreencast', {}).catch(() => {});
  }
}
function sendEvent(tab, method, params, channel) {
  if (shared.get(tab)?.paused === false) send({type: 'cdp_event', tab, method, params, ...(channel ? {channel} : {})});
}

// Sound follows live-view channels; a lease also covers crashed/restarted workers.
const mediaAudio = new Map();
async function renewTabAudio(tab) {
  const state = mediaAudio.get(tab);
  if (!state || !registration || !sharing.audio || shared.get(tab)?.paused !== false) { stopTabAudio(tab); return; }
  if (state.channels.has('public') && (!sharing.public || Date.now() > (state.publicUntil || 0))) {
    state.channels.delete('public'); state.publicRing = [];
    if (!state.channels.size) { stopTabAudio(tab); return; }
  }
  try {
    await api.scripting.executeScript({target: {tabId: tab, allFrames: true}, func: captureMediaAudio, args: [state.token]});
  } catch { /* Navigation or an inaccessible frame: retry only while watched. */ }
}
async function startTabAudio(tab, channel) {
  let state = mediaAudio.get(tab);
  if (!state) {
    if (mediaAudio.size >= 8) throw new ShimError('Too many tabs are streaming sound.');
    state = {token: crypto.randomUUID(), channels: new Set(), timer: null};
    mediaAudio.set(tab, state);
    state.timer = setInterval(() => void renewTabAudio(tab), 5000);
  }
  state.channels.add(channel);
  try {
    await api.scripting.executeScript({target: {tabId: tab, allFrames: true}, func: captureMediaAudio, args: [state.token]});
  } catch {
    stopChannelAudio(channel);
    throw new ShimError('This page does not allow media sound capture.');
  }
}
function stopTabAudio(tab) {
  const state = mediaAudio.get(tab);
  if (!state) return;
  mediaAudio.delete(tab);
  clearInterval(state.timer);
  void api.scripting.executeScript({target: {tabId: tab, allFrames: true}, func: captureMediaAudio, args: [null, state.token]}).catch(() => {});
  for (const channel of state.channels) sendEvent(tab, 'Page.audioStopped', {}, channel);
}
function stopChannelAudio(channel) {
  for (const [tab, state] of mediaAudio) {
    state.channels.delete(channel);
    if (!state.channels.size) stopTabAudio(tab);
  }
}
function relayMediaAudio(message, sender) {
  const tab = sender.tab?.id;
  const state = mediaAudio.get(tab);
  if (sender.id !== api.runtime.id || !state || message.token !== state.token ||
      !registration || !sharing.audio || shared.get(tab)?.paused !== false ||
      !safeTab(sender.tab) || !safeURL(sender.url) ||
      typeof message.data !== 'string' || message.data.length > 24000 ||
      !/^[A-Za-z0-9+/]+={0,2}$/.test(message.data) || ![44100, 48000].includes(message.rate)) return {ok: false};
  if (state.channels.has('public') && sharing.public && Date.now() < state.publicUntil) {
    const chunk = {seq: state.publicSeq = (state.publicSeq || 0) + 1,
      data: message.data, rate: message.rate, stream: `${sender.frameId}:${sender.documentId || state.token}`};
    (state.publicRing ||= []).push(chunk);
    if (state.publicRing.length > 24) state.publicRing.shift();
  }
  // Don't accumulate latency on slow networks. Each frame has its own PCM clock.
  if (socket?.readyState !== WebSocket.OPEN || socket.bufferedAmount > 256 * 1024) return {ok: true};
  for (const channel of state.channels) {
    if (channels.get(channel) === tab) sendEvent(tab, 'Page.audioChunk', {
      data: message.data, rate: message.rate, stream: `${sender.frameId}:${sender.documentId || state.token}`,
    }, channel);
  }
  return {ok: true};
}

class ShimError extends Error {}
// Messages of our own (the extension's, the page actions' and the companion's)
// that hold no page content, so a controller may see why an action failed.
const knownErrors = new Set([
  'Element not found.', 'Expected a field and text.', 'This field cannot be edited.', 'Not a text field.',
  'Not a select element.', 'No such option.', 'Expected coordinates.', 'Expected text.', 'Unsupported key.',
  'Expected scroll offsets.', 'Expected pointer coordinates.', 'Unsupported page action.', 'Page changed site.', 'Document changed.',
  'Tab grant does not permit this action.', 'Tab is paused or sharing ended.', 'Sharing ended.', 'Public sharing ended.',
  'Firefox companion is not ready.', 'Firefox companion is busy.', 'Firefox companion disconnected.', 'Native action timed out.',
  'No active tab grant', 'Control not granted', 'Action not supported', 'Document changed or grant ended', 'Script failed',
  'Firefox rejected the operation', 'Expected a content script body', 'Expected an argument array', 'Invalid key',
  'CDP is available only on Chromium.', 'Expected a tab index.', 'Expected pinned state.',
]);
function commandError(error) {
  if (error instanceof CensorError || error instanceof ShimError) return error.message;
  const message = String(error?.message || '');
  if (knownErrors.has(message)) return message;
  return 'Action failed, permission was denied, or tab grant ended.';
}
// What a screenshot with params.censor needs: black boxes over what matches, in
// every frame, then the capture, then the boxes gone. Anything that goes wrong
// before the capture is an error, never an uncensored image. Neither the
// secrets nor page content ever reach an error, a record or an event.
class CensorError extends Error {}
const censorLocks = new Map();
function censoredScreenshot(command) {
  // One at a time per tab: a second run must not remove the first one's boxes mid-capture.
  const run = (censorLocks.get(command.tab) || Promise.resolve()).then(() => censorOnce(command));
  const done = run.catch(() => {});
  censorLocks.set(command.tab, done);
  void done.then(() => { if (censorLocks.get(command.tab) === done) censorLocks.delete(command.tab); });
  return run;
}
async function censorOnce({tab, params}) {
  let plan;
  try { plan = NodeCensor.plan(params.censor, params.secrets); } catch { throw new CensorError('Unknown censor category; no screenshot taken.'); }
  if (!plan) return execute({tab, action: 'screenshot', params: {}});
  const target = {tabId: tab, allFrames: true};
  let drawn = false, masked = 0;
  try {
    try {
      await api.scripting.executeScript({target, files: ['censor.js']});
      drawn = true;
      const results = await api.scripting.executeScript({target, func: config => NodeCensor.apply(config), args: [{categories: plan.categories, secrets: plan.secrets}]});
      const covered = new Set();
      for (const r of results || []) {
        if (r && !r.error && Number.isSafeInteger(r.result?.n)) { covered.add(r.frameId); masked += r.result.n; }
      }
      // Every frame that can show content must have been reached.
      const frames = (await api.webNavigation.getAllFrames({tabId: tab})) || [];
      if (!covered.has(0) || frames.some(f => /^(https?:|about:blank|about:srcdoc)/.test(f.url || '') && !f.errorOccurred && !covered.has(f.frameId))) throw new Error('frame');
    } catch { throw new CensorError('Could not censor this page; no screenshot taken.'); }
    const shot = await execute({tab, action: 'screenshot', params: {}});
    return {...shot, censored: true, masked};
  } finally {
    if (drawn) await api.scripting.executeScript({target, func: () => NodeCensor.remove()}).catch(() => {});
  }
}
// Firefox has no tab debugger for extensions. Frames are captured on change and
// pushed like a screencast (two in flight at most); input goes through the
// companion's trusted input when it runs, else DOM actions.
async function shim(tab, channel, method, params) {
  const run = (action, extra = {}) => execute({tab, action, params: extra});
  const modifiers = params.modifiers || 0;
  const mods = {alt: !!(modifiers & 1), ctrl: !!(modifiers & 2), meta: !!(modifiers & 4), shift: !!(modifiers & 8)};
  switch (method) {
    case 'Page.enable': return {inputMode: nativeReady ? 'trusted' : 'dom'};
    case 'Page.getFrameTree': return {};
    case 'Page.startScreencast': startCast(tab, channel, params.quality); return {};
    case 'Page.stopScreencast': stopCast(channel); return {};
    case 'Page.screencastFrameAck': { const cast = casts.get(channel); if (cast) { cast.inflight = Math.max(0, cast.inflight - 1); pump(channel); } return {}; }
    case 'Page.captureScreenshot': return {data: (await capture(tab, params.quality)).data};
    case 'Page.getLayoutMetrics': {
      const t = await api.tabs.get(tab);
      const viewport = {clientWidth: t.width, clientHeight: t.height, pageX: 0, pageY: 0, offsetX: 0, offsetY: 0, scale: 1, zoom: 1};
      return {cssVisualViewport: viewport, cssLayoutViewport: {clientWidth: t.width, clientHeight: t.height, pageX: 0, pageY: 0}};
    }
    // Extensions cannot read session history: the view gets a back and a forward entry.
    case 'Page.getNavigationHistory': {
      const t = await api.tabs.get(tab);
      return {currentIndex: 1, entries: [{id: -1, url: ''}, {id: 0, url: t.url}, {id: 1, url: ''}]};
    }
    case 'Page.navigateToHistoryEntry': return run(params.entryId < 0 ? 'back' : 'forward');
    case 'Page.navigate': return run('navigate', {url: params.url});
    case 'Page.reload': return run('reload');
    case 'Input.insertText': touchCast(tab); return run('type', {text: params.text});
    case 'Input.dispatchKeyEvent':
      if (params.type === 'keyUp' || params.type === 'char') return {};
      touchCast(tab); return run('key', {key: params.key, modifiers: mods});
    case 'Input.dispatchMouseEvent': return pointer(tab, params, run);
    case 'Input.dispatchTouchEvent': {
      const point = params.touchPoints?.[0];
      if (params.type === 'touchStart' && point) return pointer(tab, {type: 'mousePressed', x: point.x, y: point.y, button: 'left'}, run);
      if (params.type === 'touchMove' && point) return pointer(tab, {type: 'mouseMoved', x: point.x, y: point.y, button: 'left'}, run);
      if (params.type === 'touchEnd') { const last = pointers.get(tab); return last ? pointer(tab, {type: 'mouseReleased', x: last.x, y: last.y, button: 'left'}, run) : {}; }
      return {};
    }
    case 'Runtime.evaluate': {
      if (!nativeReady) {
        // A live view uses this exact expression to answer the extension-backed
        // passkey hook, its heartbeat, or read a remote selection. Run only these
        // operations in the page; general evaluation still requires the companion.
        if (params.expression === REMOTE_SELECTION_EXPR) {
          const selection = await api.scripting.executeScript({target: {tabId: tab}, func: () => {
            let active = document.activeElement;
            while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
            if (active && ((active.tagName === 'INPUT' && active.type !== 'password') || active.tagName === 'TEXTAREA')) {
              try { if (active.selectionEnd > active.selectionStart) return active.value.substring(active.selectionStart, active.selectionEnd); } catch {}
            }
            return window.getSelection()?.toString() || '';
          }});
          return {result: {value: selection[0]?.result || ''}};
        }
        if (params.expression === 'globalThis.__bdPasskeyRepair?.(); globalThis.__bdPasskeyAlive = Date.now()' ||
            params.expression === 'globalThis.__bdPasskeyRepair?.(); globalThis.__bdPasskeyAlive = Date.now(); globalThis.__bdPasskeyOffer = true') {
          const offer = params.expression.endsWith('__bdPasskeyOffer = true');
          await api.scripting.executeScript({target: {tabId: tab}, world: 'MAIN', func: showOffer => {
            globalThis.__bdPasskeyRepair?.();
            globalThis.__bdPasskeyAlive = Date.now();
            if (showOffer) globalThis.__bdPasskeyOffer = true;
            return {ok: true};
          }, args: [offer]});
          return {result: {value: {ok: true}}};
        }
        const match = params.expression?.match(/^globalThis\.__bdPasskeyAnswer\?\.\(("(?:\\.|[^"\\])*"), (.+)\)$/);
        if (!match) throw new ShimError('Evaluation in Firefox requires the companion.');
        const passkeyId = JSON.parse(match[1]);
        const answer = JSON.parse(match[2]);
        if (typeof passkeyId !== 'string') throw new ShimError('Invalid passkey response.');
        await api.scripting.executeScript({target: {tabId: tab}, world: 'MAIN', func: (id, value) => {
          globalThis.__bdPasskeyAnswer?.(id, value);
          return {ok: true};
        }, args: [passkeyId, answer]});
        return {result: {value: {ok: true}}};
      }
      return {result: {value: await run('evaluate', {script: `return (${params.expression});`, args: []})}};
    }
    default: throw new ShimError(`${method} is not available in Firefox.`);
  }
}

const REMOTE_SELECTION_EXPR = `(() => {
  let a = document.activeElement;
  while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
  if (a && ((a.tagName === "INPUT" && a.type !== "password") || a.tagName === "TEXTAREA")) {
    try { if (a.selectionEnd > a.selectionStart) return a.value.substring(a.selectionStart, a.selectionEnd); } catch (e) {}
  }
  return window.getSelection()?.toString() || "";
})()`;
// A press, its drag path and the release become one trusted pointer action.
// The factor between a view's points (the tab's width, as Page.getLayoutMetrics
// tells the view) and the page's CSS pixels, measured: zoom steps, a site's own
// zoom and display scaling all end up in it. tabs.getZoom only as a fallback.
async function unzoomPoint(tab, params) {
  let zoom = 1;
  try {
    const t = await api.tabs.get(tab);
    const [frame] = await api.scripting.executeScript({target: {tabId: tab}, func: () => innerWidth});
    zoom = t.width / frame?.result;
  } catch { zoom = NaN; }
  if (!Number.isFinite(zoom) || zoom <= 0) {
    try { zoom = await api.tabs.getZoom?.(tab) ?? 1; } catch { zoom = 1; }
  }
  if (!Number.isFinite(zoom) || zoom <= 0 || Math.abs(zoom - 1) < 0.001) return params;
  const at = p => ({...p, x: p.x / zoom, y: p.y / zoom});
  const out = {...params};
  if (Number.isFinite(params.x) && Number.isFinite(params.y)) Object.assign(out, at(params));
  if (Array.isArray(params.path)) out.path = params.path.map(p => Number.isFinite(p?.x) && Number.isFinite(p?.y) ? at(p) : p);
  return out;
}
const pointers = new Map();
async function pointer(tab, params, run) {
  const button = ['left', 'middle', 'right'].indexOf(params.button);
  if (params.type === 'mouseWheel') {
    touchCast(tab);
    return run('scroll', {x: params.x || 0, y: params.y || 0, deltaX: params.deltaX || 0, deltaY: params.deltaY || 0, modifiers: params.modifiers || 0});
  }
  if (params.type === 'mousePressed') { pointers.set(tab, {x: params.x, y: params.y, button: Math.max(0, button), clickCount: params.clickCount, modifiers: params.modifiers || 0, path: []}); return {}; }
  const down = pointers.get(tab);
  if (!down && params.type === 'mouseMoved') return run('pointerMove', {x: params.x, y: params.y});
  if (!down) return {};
  if (params.type === 'mouseMoved') {
    down.path.push({x: params.x, y: params.y});
    if (down.path.length > 127) down.path.splice(1, 1);
    Object.assign(down, {lastX: params.x, lastY: params.y});
    return {};
  }
  if (params.type !== 'mouseReleased') return {};
  pointers.delete(tab);
  touchCast(tab);
  return run('click', {x: down.x, y: down.y, button: down.button, clickCount: down.clickCount, modifiers: down.modifiers,
    path: [...down.path, {x: params.x, y: params.y}]});
}
// The browser's own capture: a JPEG at CSS pixels, quick and small. The
// companion's PNG screenshot only without access to the tab's site.
async function capture(tab, quality) {
  // The quality the view asks for (its picture-quality setting), else 65.
  quality = Number.isInteger(quality) && quality >= 10 && quality <= 100 ? quality : 65;
  try {
    const data = await api.tabs.captureTab(tab, {format: 'jpeg', quality, scale: 1});
    return {data: data.split(',')[1], format: 'jpeg'};
  } catch (error) {
    if (!nativeReady) throw error;
    const r = await execute({tab, action: 'screenshot', params: {}});
    return {data: r.data, format: r.format || 'png'};
  }
}
const captureWorkers = new Map();
function startCast(tab, channel, quality) {
  stopCast(channel);
  casts.set(channel, {tab, quality, inflight: 0, last: '', seq: 0});
  if (!captureWorkers.has(tab)) captureWorkers.set(tab, {busy: false, timer: null, hot: Date.now(), failed: false});
  if (captureWorkers.get(tab).failed) sendEvent(tab, 'Page.captureStatus', {ok: false}, channel);
  void pump(channel);
}
function stopCast(channel) {
  const cast = casts.get(channel);
  casts.delete(channel);
  if (cast && ![...casts.values()].some(other => other.tab === cast.tab)) {
    clearTimeout(captureWorkers.get(cast.tab)?.timer);
    captureWorkers.delete(cast.tab);
  }
}
// One capture worker per tab, shared by all viewers. Slow viewers have their
// own acknowledgement window and cannot hold up the other viewers.
function touchCast(tab) {
  const worker = captureWorkers.get(tab);
  if (!worker) return;
  worker.hot = Date.now();
  clearTimeout(worker.timer);
  const channel = [...casts].find(([, cast]) => cast.tab === tab)?.[0];
  if (channel) worker.timer = setTimeout(() => void pump(channel), 60);
}
// Firefox resizes only the selected tab of a window: a shared tab behind another one
// keeps the size the window had when it was last in front (a window made smaller and
// larger again leaves it small), and the view shows that. Such a tab is brought to its
// window's size: tabs.warmup first (nothing visible), then, if that did not do it and
// nobody is at that window, selected for a moment and the selection given back. Once
// per size, checked at most every two seconds.
const sizeSync = new Map();
async function resyncBackgroundSize(t) {
  const state = sizeSync.get(t.id) || {checked: 0, tried: ''};
  sizeSync.set(t.id, state);
  if (Date.now() - state.checked < 2000) return false;
  state.checked = Date.now();
  const [front] = await api.tabs.query({windowId: t.windowId, active: true}).catch(() => []);
  const sized = tab => Number.isFinite(tab?.width) && Number.isFinite(tab?.height);
  if (!front || front.id === t.id || !sized(front) || !sized(t) ||
      (Math.abs(front.width - t.width) <= 2 && Math.abs(front.height - t.height) <= 2)) { state.tried = ''; return false; }
  const want = `${front.width}x${front.height}`;
  if (state.tried === want) return false;
  state.tried = want;
  try { await api.tabs.warmup?.(t.id); } catch { /* not there, or the tab cannot warm up */ }
  const fits = async () => {
    const after = await api.tabs.get(t.id).catch(() => null);
    return !after || (Math.abs(front.width - after.width) <= 2 && Math.abs(front.height - after.height) <= 2);
  };
  if (await fits()) return true;
  await new Promise(resolve => setTimeout(resolve, 150));
  if (await fits()) return true;
  const win = await api.windows?.get(t.windowId).catch(() => null);
  if (!win || win.focused) return false;
  await api.tabs.update(t.id, {active: true}).catch(() => {});
  await new Promise(resolve => setTimeout(resolve, 120));
  await api.tabs.update(front.id, {active: true}).catch(() => {});
  return true;
}
async function pump(channel) {
  const cast = casts.get(channel);
  if (!cast) return;
  const tab = cast.tab, worker = captureWorkers.get(tab);
  if (!worker || worker.busy) return;
  clearTimeout(worker.timer);
  worker.busy = true;
  try {
    const viewers = [...casts].filter(([, item]) => item.tab === tab && item.inflight < 2);
    const grant = shared.get(tab);
    if (viewers.length && grant && !grant.paused) {
      let t = await api.tabs.get(tab);
      if (!safeTab(t)) throw new Error('Tab is paused');
      if (!chromium && !t.active && await resyncBackgroundSize(t)) t = await api.tabs.get(tab);
      const frame = await capture(tab, Math.max(...viewers.map(([, item]) => item.quality || 65)));
      const current = await api.tabs.get(tab);
      // Discard captures spanning navigation, revocation or worker replacement.
      if (captureWorkers.get(tab) !== worker || shared.get(tab) !== grant || grant.paused ||
          current.url !== t.url || !safeTab(current)) return;
      for (const [viewer, item] of casts) {
        if (item.tab !== tab || item.inflight >= 2) continue;
        if (worker.failed) sendEvent(tab, 'Page.captureStatus', {ok: true}, viewer);
        if (frame.data === item.last) continue;
        item.last = frame.data;
        item.inflight++;
        sendEvent(tab, 'Page.screencastFrame', {data: frame.data, sessionId: ++item.seq,
          metadata: {deviceWidth: t.width, deviceHeight: t.height, pageScaleFactor: 1, offsetTop: 0,
            scrollOffsetX: 0, scrollOffsetY: 0, timestamp: Date.now() / 1000}}, viewer);
      }
      worker.failed = false;
    }
  } catch {
    if (!worker.failed) {
      for (const [viewer, item] of casts) if (item.tab === tab) sendEvent(tab, 'Page.captureStatus', {ok: false}, viewer);
    }
    worker.failed = true;
  } finally {
    worker.busy = false;
    if (captureWorkers.get(tab) === worker) {
      const next = [...casts].find(([, item]) => item.tab === tab)?.[0];
      if (next) worker.timer = setTimeout(() => void pump(next), worker.failed ? 2000 : Date.now() - worker.hot < 2000 ? 120 : 500);
    }
  }
}

async function handleCommand(command, connection, currentGeneration) {
  if (busy >= 16) {
    if (connection.readyState === WebSocket.OPEN) connection.send(JSON.stringify({type: 'result', id: command.id, error: 'The browser is busy with other commands. Try again.'}));
    return;
  }
  busy++;
  // While it runs the tab shows RUN and counts as touched; taking the tab back cancels it.
  const run = {tab: command.tab, id: command.id, connection, cancelled: false};
  const answer = text => { if (!run.cancelled) connection.send(text); };
  if (command.tab) { runs.add(run); touchAgentTab(command.tab); void syncTabBadges(); }
  try {
    if (command.public_grant && (!sharing.public || command.public_grant !== publicGrant)) throw new Error('Public sharing ended.');
    if (command.tab === 0 && command.action === 'follow') {
      sharing.follow = command.params?.enabled === true;
      await api.storage.local.set({followView: sharing.follow});
      await publish();
      if (socket === connection && currentGeneration === generation) answer(JSON.stringify({type: 'result', id: command.id, result: {ok: true}}));
      return;
    }
    // Tab 0: the browser's first tab, where the owner lets controllers open tabs.
    if (command.tab === 0 && ['open', 'open-tab'].includes(command.action)) {
      if (!registration || !canOpen() || !NodePolicy.pageURL(command.params?.url)) throw new Error('Opening tabs is not allowed.');
      const result = await openTab({...command.params, agent: command.action === 'open' && command.params.agent === true});
      if (socket === connection && currentGeneration === generation) answer(JSON.stringify({type: 'result', id: command.id, result}));
      return;
    }
    const grant = await grantFor(command);
    const result = await execute(command);
    // Never return data after local unsharing, expiry or replacement of a grant.
    // Navigation/close have no page data to return and may have ended the grant.
    if (!['navigate', 'back', 'forward', 'close'].includes(command.action)) {
      if (shared.get(command.tab) !== grant) throw new Error('Sharing ended.');
      await grantFor(command);
    }
    if (socket === connection && currentGeneration === generation) {
      const response = JSON.stringify({type: 'result', id: command.id, result: result ?? {}});
      answer(response.length < 8 * 1024 * 1024 ? response : JSON.stringify({type: 'result', id: command.id, error: 'Response is too large.'}));
    }
  } catch (error) {
    // Browser/CDP errors can embed page content, input text or script source.
    if (socket === connection && connection.readyState === WebSocket.OPEN) answer(JSON.stringify({type: 'result', id: command.id, error: commandError(error)}));
  } finally {
    busy--;
    if (command.tab) { runs.delete(run); touchAgentTab(command.tab); void syncTabBadges(); }
  }
}

async function connect({server, code = '', key = '', name, remember = false}) {
  if ((!/^[a-f0-9]{64}$/.test(code) && !/^[a-f0-9]{64}$/.test(key)) || code && key || !name?.trim() || name.length > 80) throw new Error('Enter a pairing code and browser name.');
  server = await requireDaemon(server);
  if (code) {
    const {rememberedNode} = await api.storage.local.get('rememberedNode');
    if (rememberedNode) await api.storage.local.set({rememberedNode: {...rememberedNode, paused: true}});
  }
  await stop();
  publicGrant = crypto.randomUUID();
  const myGeneration = generation;
  status = 'Connecting to daemon';
  failed = false;
  record(status);
  const url = new URL('/api/extension/connect', server);
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
  const connection = new WebSocket(url);
  socket = connection;
  const timeout = setTimeout(() => { if (socket === connection && !registration) void stop('Pairing timed out', true); }, 10000);
  connection.onopen = async () => {
    try { await requireDaemon(server); }
    catch { if (socket === connection) await stop('Daemon is no longer on the allowlist', true); return; }
    if (socket !== connection) return;
    status = 'Socket connected — checking pairing code';
    record(status);
    connection.send(JSON.stringify({code, key, remember, name: name.trim(), browser: chromium ? 'chromium' : 'firefox', version: api.runtime.getManifest().version}));
    code = ''; key = '';
  };
  connection.onmessage = async event => {
    if (socket !== connection) return;
    if (event.data.length > 8 * 1024 * 1024) { void stop('Invalid daemon message'); return; }
    let message;
    try { message = JSON.parse(event.data); } catch { void stop('Invalid daemon message'); return; }
    if (message.type === 'registered' && !registration) {
      if (!Number.isSafeInteger(message.expires_at) || message.expires_at !== 0 &&
          (message.expires_at * 1000 <= Date.now() || message.expires_at * 1000 > Date.now() + 28800000)) { void stop('Invalid grant'); return; }
      clearTimeout(timeout);
      const {remember_key: savedKey, proxy: proxyMessage, ...grant} = message;
      if (savedKey) {
        if (!/^[a-f0-9]{64}$/.test(savedKey)) { void stop('Invalid remembered browser key'); return; }
        await api.storage.local.set({rememberedNode: {server, name: name.trim(), key: savedKey,
          origin: api.runtime.getURL('').replace(/\/$/, ''), paused: false}});
        if (socket !== connection) {
          const {rememberedNode} = await api.storage.local.get('rememberedNode');
          if (rememberedNode?.key === savedKey) await api.storage.local.set({rememberedNode: {...rememberedNode, paused: true}});
          return;
        }
      }
      registration = {...grant, server};
      // Daemons that take signals say so; older ones close on unknown messages.
      if (message.signals === true) bdSignals.attach(send);
      void takeProxyOffer(proxyMessage, message.origins).catch(error => record(`Daemon proxy unavailable: ${error.message}`));
      if (Array.isArray(message.origins)) void updateAutoOrigins(message.origins).catch(error => record(`Daemon origin update failed: ${error.message}`));
      clientConnected = false;
      status = 'Connected';
      record(status);
      void api.storage.session.remove('pairingDraft');
      lastAnswer = Date.now();
      if (message.expires_at) expiryTimer = setTimeout(() => void stop('Grant expired'), message.expires_at * 1000 - Date.now());
      heartbeat = setInterval(() => {
        if (Date.now() - lastAnswer > 50000) void stop('Daemon stopped answering', true);
        else { send({type: 'heartbeat'}); if (nativeReady && registration?.expires_at === 0) void syncNativeGrants(); }
      }, 20000);
      void badge();
      await sharingReady;
      if (sharing.all) await shareEverything(); else publishSafely();
      void connectNativeForRegistration();
    } else if (message.type === 'authorization_revoked') {
      await api.storage.local.remove('rememberedNode');
      await stop('Browser authorization was revoked — pair again to reconnect');
    } else if (message.type === 'heartbeat') {
      lastAnswer = Date.now();
      if (Array.isArray(message.origins)) void updateAutoOrigins(message.origins).catch(error => record(`Daemon origin update failed: ${error.message}`));
      if (proxyOffer && message.proxies !== undefined) {
        try { proxyOffer.proxies = NodeProxy.choices(message.proxies); } catch { /* Keep the last good list. */ }
      }
      if (typeof message.client_connected === 'boolean' && clientConnected !== message.client_connected) {
        clientConnected = message.client_connected;
        await badge();
      }
    } else if (message.type === 'client_presence' && registration) {
      clientConnected = message.connected === true;
      await badge();
    }
    else if (message.type === 'command' && registration) void handleCommand(message, connection, myGeneration);
    else if (message.type === 'cdp' && registration) void relayCdp(message, connection, myGeneration);
    else if (message.type === 'cdp_close') closeChannel(message.channel);
    // A newer daemon may know more message types: ignore them, stay connected.
    else if (typeof message.type !== 'string') void stop('Invalid daemon message');
  };
  connection.onclose = event => { clearTimeout(timeout); if (socket === connection) void stop(registration
    ? `Connection closed (${event.code}) — pair again to reconnect`
    : `Pairing rejected or connection closed (${event.code}). Check that the code is unused, under five minutes old, and issued for this exact extension origin.`, true); };
  connection.onerror = () => { if (socket === connection) void stop('WebSocket connection failed. Check daemon URL, network/TLS, and that /api/extension/connect bypasses the login proxy.', true); };
  // Remember only non-secret convenience settings. Grants/codes/tab IDs never
  // enter persistent storage, and are never restored after a browser restart.
  await api.storage.local.set({server, name});
}

async function restoreRemembered(force = false) {
  if (restoring || registration || socket) return;
  restoring = true;
  try {
    const {rememberedNode: saved} = await api.storage.local.get('rememberedNode');
    if (!saved || saved.paused && !force) return;
    await requireDaemon(saved.server);
    if (saved.origin !== api.runtime.getURL('').replace(/\/$/, '')) {
      status = 'This extension installation differs from the one that was paired — pair this browser again';
      record(status); return;
    }
    if (!(await api.permissions.contains({origins: [permissionPattern(saved.server)]}))) {
      if (status !== 'Remembered browser needs daemon site permission — open setup') {
        status = 'Remembered browser needs daemon site permission — open setup';
        record(status);
      }
      return;
    }
    if (force) await api.storage.local.set({rememberedNode: {...saved, paused: false}});
    await connect({server: saved.server, key: saved.key, name: saved.name});
  } catch (error) { await stop(error?.message || 'Remembered browser could not reconnect', true); }
  finally { restoring = false; }
}

async function applyShare(message) {
  if (!registration || (registration.expires_at !== 0 && Date.now() >= registration.expires_at * 1000)) throw new Error('Pair first.');
  if (!Array.isArray(message.tabs) || message.tabs.length > 128) throw new Error('Select at most 128 tabs.');
  const next = new Map();
  for (const id of new Set(message.tabs)) {
    const tab = await api.tabs.get(id);
    if (!safeTab(tab)) throw new Error('This tab cannot be shared.');
    if (message.urls?.[id] !== tab.url) throw new Error('Tab changed since it was displayed. Reopen the popup and select it again.');
    // An unchanged tab keeps its grant object, so its live views stay open.
    const previous = shared.get(id);
    next.set(id, previous?.control === (message.control === true) ? previous : {origin: new URL(tab.url).origin, control: message.control === true, paused: false});
  }
  // Tabs that leave the set are taken back: their commands end, the debugger goes.
  for (const id of shared.keys()) if (!next.has(id)) tabTakenBack(id);
  shared = next;
  sharing.control = message.control === true;
  await api.storage.local.set({shareControl: sharing.control});
  // An attached tab that was view-only before has no passkey hook yet.
  if (chromium) for (const id of shared.keys()) void attach(id).then(() => hookPasskeys(id)).catch(() => hooked.delete(id));
  else for (const id of shared.keys()) void hookPasskeys(id).catch(() => hooked.delete(id));
  await Promise.all([...attached].filter(id => !shared.has(id)).map(detach));
  await publish();
  return {ok: true};
}

async function localMessage(message, sender) {
  // Accept only our own extension UI, never a content script or web page.
  if (message.type === 'dashboardPair') return dashboardMessage(message, sender);
  const uiURL = new URL(sender.url || 'about:blank');
  const popupURL = new URL(api.runtime.getURL('popup.html'));
  if (sender.id !== api.runtime.id || sender.tab?.incognito ||
      uiURL.protocol !== popupURL.protocol || uiURL.host !== popupURL.host ||
      uiURL.pathname !== popupURL.pathname) throw new Error('Extension UI only.');
  await historyReady;
  if (message.type === 'configureDashboard') {
    const server = await requireDaemon(message.server);
    await api.storage.local.set({server, name: message.name || ''});
    await installDashboardBridge();
    return {ok: true};
  }
  if (message.type === 'prepareDashboard') {
    const server = NodePolicy.serverURL(message.server);
    const name = (message.name || '').trim() || await defaultName();
    if (name.length > 80) throw new Error('Use a browser name of at most 80 characters.');
    const current = await daemonPolicy();
    if (!current.origins.includes(server)) {
      if (current.managed) throw new Error('Your administrator allows only specific daemons, and this is not one of them.');
      // Typing the address into this popup is the consent; a web page cannot do this.
      await api.storage.local.set({daemonAllowlist: [...current.origins, server], daemonAllowlistMode: 'custom'});
      policyCache = null;
    }
    await api.storage.local.set({server, name});
    await api.storage.session.set({pairIntent: {server, name, remember: message.remember === true, control: message.control !== false, expires: Date.now() + 300000}});
    return {ok: true};
  }
  if (message.type === 'finishDashboard') {
    await installDashboardBridge();
    return {ok: true};
  }
  if (message.type === 'approveDashboard') {
    const {dashboardPairing: pending} = await api.storage.session.get('dashboardPairing');
    if (!pending || pending.expires <= Date.now()) throw new Error('Dashboard request expired. Click Pair browser again.');
    if (!(await dashboardOrigins()).includes(pending.server)) throw new Error('Daemon policy or permission changed. Request pairing again.');
    await api.storage.session.remove('dashboardPairing');
    approvalPending = 0;
    // The control choice applies to the tabs shared from now on (and new tabs).
    sharing.control = message.control === true;
    await api.storage.local.set({shareControl: sharing.control});
    const name = (message.name || '').trim() || await defaultName();
    await connect({server: pending.server, code: pending.code, name, remember: pending.remember && message.remember === true});
    return {ok: true};
  }
  if (message.type === 'rejectDashboard') {
    await api.storage.session.remove('dashboardPairing');
    approvalPending = 0;
    await badge();
    record('Dashboard pairing declined');
    return {ok: true};
  }
  if (message.type === 'prepareConnect') {
    const server = await requireDaemon(message.server);
    if (!/^[a-f0-9]{64}$/.test(message.code) || !message.name?.trim() || message.name.length > 80) throw new Error('Enter a 64-character pairing code and browser name.');
    await api.storage.local.set({server, name: message.name});
    await stop('Waiting for daemon site permission');
    pendingConnection = {server, code: message.code, name: message.name, remember: message.remember === true};
    pendingTimer = setTimeout(() => { if (pendingConnection) void stop('Daemon permission was not granted — connect again when ready'); }, 60000);
    await connectPrepared();
    return {ok: true};
  }
  if (message.type === 'finishConnect') { await connectPrepared(); return {ok: true}; }
  if (message.type === 'setDaemonAllowlist') {
    const current = await daemonPolicy();
    if (current.managed) throw new Error('The daemon allowlist is managed by your administrator.');
    const origins = NodePolicy.daemonOrigins(message.origins);
    await api.storage.local.set({daemonAllowlist: origins, daemonAllowlistMode: 'custom'});
    policyCache = null;
    if (registration && !origins.includes(registration.server)) await stop('Daemon was removed from the allowlist');
    return {ok: true};
  }
  if (message.type === 'setDaemonOriginMode') {
    const current = await daemonPolicy();
    if (current.managed) throw new Error('Daemon origin settings are managed by your administrator.');
    if (message.mode === 'auto') {
      const discoveryOrigin = NodePolicy.serverURL(message.discoveryOrigin || '');
      discoveryCache = null;
      const origins = await discoverDaemonOrigins(discoveryOrigin);
      await api.storage.local.set({daemonAllowlistMode: 'auto', daemonDiscoveryOrigin: discoveryOrigin});
      if (registration && !origins.includes(registration.server)) await stop('Daemon is no longer on the automatic origin list');
    } else if (message.mode === 'custom') {
      await api.storage.local.set({daemonAllowlistMode: 'custom', daemonAllowlist: current.origins});
    } else throw new Error('Choose automatic or custom daemon origins.');
    policyCache = null;
    return {ok: true};
  }
  if (message.type === 'state') {
    let allowlist;
    try { allowlist = await daemonPolicy(); } catch (error) { allowlist = {managed: true, origins: [], error: error.message}; }
    await sharingReady;
    try { await cachedPolicy(); } catch { /* Shown through `allowlist` below. */ }
    const tabs = (await api.tabs.query({})).filter(safeTab).map(t => ({id: t.id, title: t.title || '', url: t.url, active: t.active,
      icon: /^(https:|data:image\/)/.test(t.favIconUrl || '') ? t.favIconUrl : '',
      control: shared.get(t.id)?.control || false, shared: shared.has(t.id)}));
    const {dashboardPairing} = await api.storage.session.get('dashboardPairing');
    const {rememberedNode} = await api.storage.local.get('rememberedNode');
    const permissions = await hasHistoryAccess();
    const savedSuggestions = await api.storage.local.get('addressSuggestions');
    const addressSuggestions = permissions && savedSuggestions.addressSuggestions === true;
    const [current] = await api.tabs.query({active: true, lastFocusedWindow: true});
    const currentTab = current && safeTab(current) ? {id: current.id, title: current.title || '', url: current.url, shared: shared.has(current.id), control: shared.get(current.id)?.control || false, agent: agentTabs.has(current.id)} : null;
    const [activeTab] = proxyOffer ? await api.tabs.query({active: true, lastFocusedWindow: true}) : [];
    const proxy = proxyOffer ? {perTab: !chromium, tab: activeTab ? (tabProxies.has(activeTab.id) ? {own: true, pick: tabProxies.get(activeTab.id)} : {own: false}) : null, choices: proxyOffer.proxies, selected: proxyChoice, host: proxyOffer.host, port: proxyOffer.port, node: proxyOffer.node, blocked: proxyBlocked, permitted: await api.permissions.contains(proxyPermissions())} : null;
    return {currentTab, groupsSupported: groupsSupported(), proxy, allowlist, rememberedBrowser: rememberedNode ? {server: rememberedNode.server, name: rememberedNode.name, paused: rememberedNode.paused} : null, dashboardRequest: dashboardPairing?.expires > Date.now() ? {server: dashboardPairing.server, remember: dashboardPairing.remember, control: dashboardPairing.control !== false} : null, status, history, connecting: !!pendingConnection || !!socket && !registration, registration, tabs, saved: await api.storage.local.get(['server', 'name', 'rememberPreference']), defaultName: await defaultName(), sharing, version: api.runtime.getManifest().version, chromium, nativeReady, addressSuggestions, android, localApi: await localApi.status(), signals: bdSignals.status()};
  }
  if (message.type === 'connect') { await connect(message); return {ok: true}; }
  if (message.type === 'cancelConnect') { await stop('Daemon site permission denied — setup fields saved'); return {ok: true}; }
  if (message.type === 'resumeRemembered') { await restoreRemembered(true); return {ok: true}; }
  if (message.type === 'forgetRemembered') {
    if (socket?.readyState !== WebSocket.OPEN) throw new Error('Reconnect first, or revoke this browser from the dashboard.');
    send({type: 'forget'});
    await api.storage.local.remove('rememberedNode');
    await stop('Remembered browser forgotten'); return {ok: true};
  }
  if (message.type === 'stop') {
    const {rememberedNode} = await api.storage.local.get('rememberedNode');
    if (rememberedNode) await api.storage.local.set({rememberedNode: {...rememberedNode, paused: true}});
    await stop('Sharing stopped — automatic reconnect paused'); return {ok: true};
  }
  if (message.type === 'native') {
    if (!registration) throw new Error('Pair this browser first.');
    if (message.enable) { await enableNative(); if (registration) await syncNativeGrants(); }
    else { disconnectNative(); publishSafely(); }
    return {ok: true};
  }
  if (message.type === 'share') return applyShare(message);
  if (message.type === 'autoShare') {
    sharing.autoShare = message.enabled === true;
    await api.storage.local.set({autoShare: sharing.autoShare});
    publishSoon();
    return {ok: true};
  }
  if (message.type === 'shareTab') {
    // The tab in front, on or off: the popup's one-click toggle.
    await setTabShared(await api.tabs.get(message.tab), message.enabled === true);
    return {ok: true};
  }
  if (message.type === 'agentGroup') {
    sharing.agentGroup = message.enabled === true;
    await api.storage.local.set({agentGroup: sharing.agentGroup});
    return {ok: true};
  }
  if (message.type === 'agentIdle') {
    if (!AGENT_IDLE_CHOICES.includes(message.minutes)) throw new Error('Choose 10, 30 or 60 minutes, or never.');
    sharing.agentIdle = message.minutes;
    await api.storage.local.set({agentIdle: sharing.agentIdle});
    return {ok: true};
  }
  if (message.type === 'shareFiles') {
    if (message.enabled && !(await api.permissions.contains({origins: chromium
        ? ['http://*/*', 'https://*/*'] : ['<all_urls>'],
        ...(!chromium ? {permissions: ['webRequest', 'webRequestBlocking', 'webRequestFilterResponse']} : {})}))) throw new Error('Site access is needed for file transfer.');
    sharing.files = message.enabled === true;
    await api.storage.local.set({shareFiles: sharing.files});
    if (!sharing.files) for (const tab of fileTabs.keys()) stopFileTab(tab);
    if (sharing.files && !chromium) installFirefoxFileFilter();
    publishSoon();
    return {ok: true};
  }
  if (message.type === 'sharePublic') {
    sharing.public = message.enabled === true;
    publicGrant = crypto.randomUUID();
    for (const state of mediaAudio.values()) { state.publicRing = []; state.publicUntil = 0; }
    await api.storage.local.set({sharePublic: sharing.public});
    publishSoon();
    return {ok: true};
  }
  if (message.type === 'setProxy') {
    await proxyReady;
    const id = typeof message.id === 'string' && message.id ? message.id : null;
    if (id && id !== NodeProxy.DIRECT && !proxyOffer?.proxies.some(p => p.id === id)) throw new Error('This daemon does not offer that proxy.');
    if (id && !proxyOffer) throw new Error('Connect to a daemon that offers a proxy first.');
    if (id && !(await api.permissions.contains(proxyPermissions()))) throw new Error('Grant proxy access first.');
    proxyChoice = id;
    await api.storage.local.set({proxyChoice: id});
    await applyProxy();
    void badge();
    return {ok: true};
  }
  if (message.type === 'signals') {
    await bdSignals.setEnabled(message.enabled === true);
    return {ok: true, signals: bdSignals.status()};
  }
  if (message.type === 'localApi') {
    await localApi.setEnabled(message.enabled === true);
    return {ok: true, localApi: await localApi.status()};
  }
  if (message.type === 'shareAudio') {
    sharing.audio = message.enabled === true;
    await api.storage.local.set({shareAudio: sharing.audio});
    if (!sharing.audio) for (const tab of mediaAudio.keys()) stopTabAudio(tab);
    publishSoon();
    return {ok: true};
  }
  if (message.type === 'addressSuggestions') {
    const enabled = message.enabled === true;
    if (enabled && !(await hasHistoryAccess())) {
      throw new Error('Grant history and bookmark access first.');
    }
    await api.storage.local.set({addressSuggestions: enabled});
    return {ok: true};
  }
  if (message.type === 'follow') {
    sharing.follow = message.enabled === true;
    await api.storage.local.set({followView: sharing.follow});
    publishSoon();
    return {ok: true};
  }
  if (message.type === 'shareAll') {
    // Off keeps what is shared now; the tabs can then be switched off one by one.
    sharing.all = message.enabled === true;
    await api.storage.local.set({shareAll: sharing.all});
    if (sharing.all) await shareEverything(); else publishSoon();
    return {ok: true};
  }
  if (message.type === 'setControl') {
    // The same grant objects stay: open live views keep running, with or without input.
    sharing.control = message.control === true;
    await api.storage.local.set({shareControl: sharing.control});
    for (const grant of shared.values()) grant.control = sharing.control;
    for (const id of shared.keys()) void hookPasskeys(id).catch(() => hooked.delete(id));
    await publish();
    return {ok: true};
  }
  throw new Error('Unknown action.');
}

api.runtime.onMessage.addListener((message, sender, respond) => {
  if (message?.type === 'domRoute') {
    const pending = domRoutes.get(message.token);
    if (sender.id === api.runtime.id && pending && sender.tab?.id === pending.tab &&
        shared.get(pending.tab) === pending.grant && !pending.grant.paused &&
        safeURL(sender.url) && sender.url === message.url &&
        pending.permitted.some(frame => frame.frameId === sender.frameId && frame.result.url === message.url) &&
        Number.isFinite(message.x) && Number.isFinite(message.y)) {
      pending.resolve({id: sender.frameId, url: message.url, x: message.x, y: message.y,
        scaleX: Number.isFinite(message.scaleX) && message.scaleX > 0 ? message.scaleX : 1,
        scaleY: Number.isFinite(message.scaleY) && message.scaleY > 0 ? message.scaleY : 1});
    }
    respond({ok: true});
    return false;
  }
  if (message?.type === 'passkeyHook') {
    const tab = sender.tab?.id;
    const grant = shared.get(tab);
    void (async () => {
      if (sender.id !== api.runtime.id || sender.frameId !== 0 || !registration || !grant?.control || grant.paused ||
          !message.payload || typeof message.payload !== 'string') throw new Error('Passkey request is not allowed for this tab.');
      const current = await api.tabs.get(tab);
      if (!safeTab(current) || new URL(current.url).origin !== grant.origin) throw new Error('The shared page changed.');
      sendEvent(tab, 'Runtime.bindingCalled', {name: '__bdPasskey', payload: message.payload});
      respond({ok: true});
    })().catch(error => respond({error: error.message}));
    return true;
  }
  // Sound and file chunks of the shared pages: they check their own grants at once,
  // and must not wait for what the popup does.
  if (message?.type === 'mediaAudio') { respond(relayMediaAudio(message, sender)); return; }
  if (message?.type === 'fileBridge') {
    void fileBridgeMessage(message, sender).then(respond, error => respond({error: error.message}));
    return true;
  }
  // Keep the response channel open in both Chromium and Firefox.
  // Serialize grant updates so Stop cannot race an in-flight Share.
  tabSerial = tabSerial.then(() => localMessage(message, sender)).then(
    value => respond(value), error => respond({error: error.message}));
  return true;
});
api.tabs.onRemoved.addListener(id => { cancelTabCommands(id); releaseAgentTab(id); tabBadges.delete(id); tabProxies.delete(id); iconTabs.delete(id); protectedNavigations.delete(id); shared.delete(id); hooked.delete(id); void detach(id); publishSoon(); });
let publishTimer = null;
function publishSoon() { clearTimeout(publishTimer); publishTimer = setTimeout(publishSafely, 150); }
// Stop interception and other debugger overrides before a protected document
// commits. Waiting for tabs.onUpdated / frameNavigated can leave its request
// suspended by Fetch.enable, so it never reaches either commit notification.
api.webNavigation.onBeforeNavigate.addListener(({tabId, frameId, url}) => {
  const grant = shared.get(tabId);
  if (!grant || frameId !== 0 || safeURL(url)) return;
  protectedNavigations.add(tabId);
  grant.paused = true;
  void detach(tabId);
  publishSoon();
});
const finishProtectedNavigation = ({tabId, frameId}) => {
  if (frameId === 0 && protectedNavigations.delete(tabId)) publishSoon();
};
api.webNavigation.onCommitted.addListener(finishProtectedNavigation);
api.webNavigation.onErrorOccurred.addListener(finishProtectedNavigation);
api.tabs.onUpdated.addListener((id, change, tab) => {
  if (change.groupId !== undefined) agentGroupChanged(id, change.groupId);
  // Browsers drop a tab's own badge when it navigates: put it back.
  if (tabBadges.has(id) && (change.status || change.url)) { tabBadges.delete(id); void syncTabBadges(); }
  const grant = shared.get(id);
  if (!grant) return;
  if (change.url) {
    hooked.delete(id);
    // Sharing follows the tab. A page that must not be shared pauses it at once,
    // before anything of that page is captured or relayed.
    grant.paused = !safeTab({id, incognito: tab?.incognito, url: change.url});
    if (!grant.paused) grant.origin = new URL(change.url).origin;
    if (!chromium) sendEvent(id, 'Page.frameNavigated', {frame: {id: String(id), url: change.url}});
  }
  if (!chromium && change.status === 'loading') { sendEvent(id, 'Page.frameStartedLoading', {frameId: String(id)}); touchCast(id); }
  if (!chromium && change.status === 'complete') { sendEvent(id, 'Page.loadEventFired', {timestamp: Date.now() / 1000}); touchCast(id); }
  if (grant.paused) void detach(id);
  if (change.status === 'complete' && mediaAudio.has(id)) void renewTabAudio(id);
  if (change.status === 'complete' && !chromium && grant.control && !grant.paused) void hookPasskeys(id).catch(() => hooked.delete(id));
  if (change.status === 'complete' && fileTabs.get(id)?.channels.size) void installFilePages(id);
  if (change.url || change.title || change.favIconUrl || change.status === 'complete' || change.pinned !== undefined) publishSoon();
});
api.tabs.onMoved.addListener(() => { if (registration) publishSoon(); });
// Which shared tab is in front: recordings follow it.
api.tabs.onActivated.addListener(({tabId} = {}) => {
  touchAgentTab(tabId);
  void syncShareMenu();
  if (registration) publishSoon();
});
api.tabs.onCreated.addListener(tab => {
  // A restored tab gets its stored pick back once the session store has filled it in.
  setTimeout(() => { void loadTabProxy(tab.id); }, 400);
  // A popup or new tab of an agent's tab is the agent's too.
  void claimOpenedTab(tab).catch(() => {});
  if (!registration || !(sharing.all || sharing.autoShare) || tab.incognito) return;
  // Paused until it shows a shareable page; then listed like any other shared tab.
  shared.set(tab.id, {origin: null, control: sharing.control, paused: true});
  publishSoon();
});
if (chromium) api.debugger.onEvent.addListener((source, method, params) => {
  const grant = shared.get(source.tabId);
  if (!grant || !registration) return;
  if (method === 'Fetch.requestPaused' && fileTabs.get(source.tabId)?.network && !fileTabs.get(source.tabId)?.automationFetch) {
    void interceptFileResponse(source.tabId, params).catch(() => cdp(source.tabId, 'Fetch.continueRequest', {requestId: params.requestId}).catch(() => {}));
    return;
  }
  if (method === 'Page.fileChooserOpened' && fileTabs.has(source.tabId)) {
    void interceptFileChooser(source.tabId, params).catch(() => {});
    return;
  }
  if (method === 'Page.frameNavigated' && !params.frame.parentId) {
    grant.paused = protectedNavigations.has(source.tabId) || !safeURL(params.frame.url);
    if (!grant.paused) grant.origin = new URL(params.frame.url).origin;
    else void detach(source.tabId);
    publishSoon();
  }
  // Runtime is enabled for the passkey hook: its events leave only for CDP clients.
  if (method.startsWith('Runtime.') && !(method === 'Runtime.bindingCalled' && params.name === '__bdPasskey') &&
      ![...automations.values()].includes(source.tabId)) return;
  if (method === 'Page.screencastFrame') {
    api.debugger.sendCommand({tabId: source.tabId}, 'Page.screencastFrameAck', {sessionId: params.sessionId}).catch(() => {});
    const cast = castState(source.tabId);
    if (cast.inflight >= CAST_WINDOW) { cast.pending = params; return; }
    cast.inflight++;
  }
  sendEvent(source.tabId, method, params);
});
if (chromium) api.debugger.onDetach.addListener((source, reason) => {
  attached.delete(source.tabId);
  hooked.delete(source.tabId);
  castViewers.delete(source.tabId);
  screencasts.delete(source.tabId);
  // Clicking the browser's "Cancel debugging" bar revokes sharing, and is never
  // silently undone by the next remote request. Other detaches (a browser page,
  // a crash) only end the attachment; the next request attaches again.
  if (reason === 'canceled_by_user') shared.delete(source.tabId);
  for (const [channel, tab] of channels) if (tab === source.tabId) channels.delete(channel);
  publishSafely();
});
api.permissions.onAdded.addListener(() => { ensureProxyListeners(); void historyReady.then(async () => { await connectPrepared(); await installDashboardBridge(); }).catch(() => stop('Could not start connection after permission grant')); });
api.permissions.onRemoved.addListener(() => { void stop('Permissions removed'); });
api.commands?.onCommand.addListener((command, tab) => {
  if (command === 'toggle-share-tab') void toggleTab(tab);
  if (command === 'stop-sharing') {
    void api.storage.local.get('rememberedNode').then(async ({rememberedNode}) => {
      if (rememberedNode) await api.storage.local.set({rememberedNode: {...rememberedNode, paused: true}});
      await stop('Sharing stopped by keyboard shortcut — automatic reconnect paused');
    });
  }
});
void badge();
// Whatever the last run left in the browser's proxy settings is stale: this
// worker holds no connection yet (the proxy returns once it has one).
void proxyReady.then(() => { ensureProxyListeners(); return clearBrowserProxy(); }).catch(() => {});
buildTabMenu();
// (Firefox for Android has the menus API without the tab menu's events.)
if (menus?.onShown) menus.onShown.addListener(tabMenuShown);
if (menus?.onClicked) {
  menus.onClicked.addListener((info, tab) => { void tabMenuClicked(info, tab).catch(error => record(`Tab menu failed: ${error.message}`)); });
}

// An update waits until the extension is idle, which a connected browser never
// is: apply it at once. A remembered browser reconnects by itself afterwards.
api.runtime.onUpdateAvailable?.addListener(() => {
  record('Extension update available — restarting it');
  void historyWrites.then(() => api.runtime.reload());
});

void historyReady.then(installDashboardBridge).catch(() => record('Dashboard integration unavailable — open extension setup to grant site access'));

// Safety net for a remembered browser: whatever ended the connection (a daemon
// restart, a failed attempt that scheduled nothing), try again every minute.
api.alarms.onAlarm.addListener(alarm => {
  if (alarm.name === 'node-reconnect' || alarm.name === 'node-keepalive') void historyReady.then(() => restoreRemembered());
  if (alarm.name === 'agent-sweep') void sweepAgentTabs().catch(() => {});
});
// Agent tabs nobody touched for the chosen time close here (the worker sleeps, alarms do not).
void api.alarms.create('agent-sweep', {delayInMinutes: 1, periodInMinutes: 1});
void api.alarms.create('node-keepalive', {delayInMinutes: 1, periodInMinutes: 1});
void api.alarms.clear('daemon-policy-refresh');
void historyReady.then(() => restoreRemembered());

api.storage.onChanged.addListener((changes, area) => {
  if (area !== 'managed' && !(area === 'local' && (changes.daemonAllowlist || changes.daemonAllowlistMode || changes.daemonDiscoveryOrigin))) return;
  policyCache = null;
  void (async () => {
    const server = registration?.server || pendingConnection?.server || (socket && new URL(socket.url).origin.replace(/^ws/, 'http'));
    if (server) {
      try { await requireDaemon(server); }
      catch { await stop('Daemon is no longer on the allowlist'); }
    }
    await installDashboardBridge();
  })().catch(() => stop('Daemon allowlist could not be loaded'));
});

void sharingReady.then(() => { if (!chromium && sharing.files) installFirefoxFileFilter(); }).catch(() => {});
