// Real policy boundaries plus background-worker behavior, using a mocked browser
// transport. Run with node --test browser/check.mjs; no npm dependencies.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import {test} from 'node:test';
import {webcrypto} from 'node:crypto';

const source = name => readFileSync(new URL(`extension/${name}`, import.meta.url), 'utf8');

test('the session chip and profile menu follow the selected tab owner', () => {
  const html = readFileSync(new URL('../handoff.html', import.meta.url), 'utf8');
  const start = html.indexOf('function currentTab() {');
  const end = html.indexOf('function showProfMenu(', start);
  assert.ok(start >= 0 && end > start);
  const elements = {profChipOwner: {hidden: true, innerHTML: ''}, profMenu: {hidden: false}, pmContext: {innerHTML: ''}};
  const alpha = {agent_name: 'Alpha', since: 1, from: 'node', conversation: 'a'};
  const beta = {agent_name: 'Beta', since: 2, from: 'node', conversation: 'b'};
  const context = vm.createContext({
    $: id => elements[id], E: {profChip: {title: ''}},
    sess: {profile: 'test', name: 'Demo', clients: [alpha, beta]},
    target: {sessionId: 'session'}, pageId: 'one', sharedBrowserId: null,
    tabsAll: [{id: 'one', sessionId: 'session', owner: alpha}, {id: 'two', sessionId: 'session', owner: beta}, {id: 'three', sessionId: 'session'}],
    agentShort: c => c.agent_name, tabOwnerLabel: c => c.agent_name,
    agentSvg: () => '', esc: value => String(value).replaceAll('<', '&lt;').replaceAll('>', '&gt;'),
  });
  vm.runInContext(html.slice(start, end), context);
  context.renderTabOwner();
  assert.match(elements.profChipOwner.innerHTML, /Alpha/);
  context.pageId = 'two';
  context.renderTabOwner();
  assert.match(elements.profChipOwner.innerHTML, /Beta/);
  assert.match(elements.pmContext.innerHTML, /class="pm-client current"[^>]*>[^<]*<span>Beta · Current tab/);
  context.pageId = 'three';
  context.renderTabOwner();
  assert.match(elements.profChipOwner.innerHTML, /Unowned/);
  assert.doesNotMatch(elements.pmContext.innerHTML, /class="pm-client current"/);
  context.target.sessionId = 'other';
  context.pageId = 'two';
  context.renderTabOwner();
  assert.match(elements.profChipOwner.innerHTML, /Checking/);
  assert.doesNotMatch(elements.profChipOwner.innerHTML, /Beta/);
  context.sharedBrowserId = 'shared';
  context.renderTabOwner();
  assert.equal(elements.profChipOwner.hidden, true);
});

const policy = vm.createContext({URL});
vm.runInContext(source('policy.js'), policy);
const {NodePolicy: p} = policy;

test('transport accepts TLS or loopback only, without URL credentials', () => {
  for (const u of ['https://browser.example.org', 'http://127.0.0.1:3001', 'http://[::1]:3001']) assert.equal(p.serverURL(u), u);
  for (const u of ['http://browser.example.org', 'ws://localhost', 'https://u:p@example.org', 'https://example.org/path', 'https://example.org/?auth=code', 'https://example.org/#code']) assert.throws(() => p.serverURL(u));
});
test('read grants never accept input, evaluation, navigation or protocol escapes', () => {
  for (const action of ['screenshot', 'snapshot']) assert.ok(p.allowed({tab: 1, action, params: {}}, false));
  for (const action of ['type', 'click', 'navigate', 'focus', 'close', 'cdp']) assert.equal(p.allowed({tab: 1, action, params: {method: 'Runtime.evaluate', url: 'https://example.org'}}, false), false);
  for (const method of ['Browser.close', 'Target.attachToTarget', 'Target.createTarget', 'Storage.getCookies', 'Network.getAllCookies', 'DOM.setFileInputFiles', 'Page.navigate', 'Page.addScriptToEvaluateOnNewDocument']) assert.equal(p.allowed({tab: 1, action: 'cdp', params: {method}}, true), false);
  assert.ok(p.allowed({tab: 1, action: 'cdp', params: {method: 'Runtime.evaluate'}}, true));
  for (const url of ['file:///etc/passwd', 'javascript:alert(1)', 'chrome://settings', 'https://u:p@example.org']) assert.equal(p.allowed({tab: 1, action: 'navigate', params: {url}}, true), false);
});
test('malformed and oversized commands are rejected', () => {
  for (const command of [null, {}, {tab: '1', action: 'screenshot', params: {}}, {tab: 1, action: 'snapshot', params: []}, {tab: 1, action: 'type', params: {text: 'x'.repeat(140000)}}]) assert.equal(p.allowed(command, true), false);
});

// Manual sharing unless a test says otherwise: most check per-tab grants.
function harness(firefox = false, stored = {shareAll: false}, userAgent = '', session = {}, contextMenus = false) {
  const listeners = {};
  // Every listener of an event (`listeners` keeps the last one only).
  const allListeners = {};
  const calls = [];
  const sockets = [];
  const event = name => ({addListener: fn => { listeners[name] = fn; (allListeners[name] ||= []).push(fn); }});
  const tabs = new Map([
    [1, {id: 1, title: 'Shared', url: 'https://one.example/', incognito: false}],
    [2, {id: 2, title: 'Private', url: 'https://two.example/', incognito: true}],
    [3, {id: 3, title: 'Daemon', url: 'https://daemon.example/', incognito: false}],
    [4, {id: 4, title: 'Other', url: 'https://four.example/', incognito: false}],
  ]);
  class Socket {
    static OPEN = 1;
    constructor(url) { this.url = url; this.readyState = 1; this.sent = []; sockets.push(this); }
    send(data) { this.sent.push(JSON.parse(data)); }
    close() { this.readyState = 3; }
    receive(message) { this.onmessage({data: JSON.stringify(message)}); }
  }
  const api = {
    runtime: {id: 'test', getURL: s => `chrome-extension://test/${s}`, getManifest: () => ({version: '0.3.1'}), onMessage: event('message')},
    tabs: {get: async id => { if (!tabs.has(id)) throw Error('No tab'); return tabs.get(id); }, query: async () => [...tabs.values()], onRemoved: event('removed'), onUpdated: event('updated'), onCreated: event('created'), onActivated: event('activated'), onMoved: event('moved'),
      update: async (...args) => { calls.push(['update', ...args]); }, remove: async id => tabs.delete(id),
      captureTab: async () => { calls.push(['capture']); return 'data:image/jpeg;base64,/9jframe'; },
      create: async props => { const id = 100 + tabs.size; tabs.set(id, {id, title: '', url: props.url, incognito: false, windowId: 1}); calls.push(['create', props]); return tabs.get(id); }},
    debugger: {attach: async target => { calls.push(['attach', target]); }, detach: async target => { calls.push(['detach', target]); },
      sendCommand: async (...args) => { calls.push(['cdp', ...args]); return {data: 'image'}; }, onDetach: event('detach'), onEvent: event('cdpEvent')},
    alarms: {clear: async () => false, create: async () => {}, onAlarm: event('alarm')},
    webNavigation: {getAllFrames: async () => [{frameId: 0, url: 'https://one.example/'}], onBeforeNavigate: event('beforeNavigate'), onCommitted: event('committed'), onErrorOccurred: event('navigationError')},
    action: {setBadgeText: async () => {}, setBadgeBackgroundColor: async () => {}, setBadgeTextColor: async () => {}, setTitle: async () => {}, setIcon: async () => {}},
    storage: {local: {set: async data => { calls.push(['store', data]); }, get: async () => ({managedAllowlistSeen: true, ...stored}), remove: async () => {}},
      session: {get: async keys => Object.fromEntries([keys].flat().filter(k => k in session).map(k => [k, structuredClone(session[k])])),
        set: async data => { Object.assign(session, structuredClone(data)); }, remove: async keys => { for (const k of [keys].flat()) delete session[k]; }},
      managed: {get: async () => ({allowedDaemonOrigins: ['https://daemon.example'], ...(stored.managed || {})})}, onChanged: event('storage')},
    scripting: {executeScript: async args => {
      calls.push(['script', args]);
      const url = tabs.get(args.target.tabId)?.url;
      if (args.func.name === 'installDomRoute') return [{frameId: 0, result: {url}}];
      if (args.func.toString().includes('__bdDomRoutes?.get(token)?.route')) {
        listeners.message({type: 'domRoute', token: args.args[0], x: args.args[2], y: args.args[3], url},
          {id: 'test', tab: {id: args.target.tabId}, frameId: 0, url}, () => {});
      }
      return [{frameId: 0, result: 'snapshot'}];
    }},
    permissions: {contains: async () => true, request: async () => true, onAdded: event('permissionAdded'), onRemoved: event('permission')}, commands: {onCommand: event('shortcut')},
  };
  // Native messaging ports the extension opened, with what it posted.
  const nativePorts = [];
  api.runtime.connectNative = name => {
    const port = {name, posted: [], listeners: [], postMessage(m) { this.posted.push(structuredClone(m)); }, disconnect() {},
      onDisconnect: {addListener() {}}, onMessage: {addListener(fn) { port.listeners.push(fn); }},
      receive(m) { for (const fn of port.listeners) fn(m); }};
    nativePorts.push(port);
    return port;
  };
  const tabValues = new Map();
  if (firefox) api.sessions = {setTabValue: async (tab, key, value) => { tabValues.set(`${tab}:${key}`, value); }, removeTabValue: async (tab, key) => { tabValues.delete(`${tab}:${key}`); },
    getTabValue: async (tab, key) => tabValues.get(`${tab}:${key}`)};
  const menu = {created: [], updated: []};
  if (firefox) api.menus = {removeAll: async () => { menu.created.length = 0; }, create: o => { menu.created.push(o); }, update: async (id, o) => { menu.updated.push([id, o]); }, refresh: async () => {},
    onShown: event('menuShown'), onClicked: event('menuClicked')};
  // Chromium's menus: no tab context and no menu-shown event.
  if (contextMenus) api.contextMenus = {removeAll: async () => { menu.created.length = 0; }, create: o => { menu.created.push(o); }, update: async (id, o) => { menu.updated.push([id, o]); },
    onClicked: event('menuClicked')};
  if (firefox) api.runtime.getBrowserInfo = async () => ({name: 'Firefox'});
  // A canvas that remembers what was drawn on it, for the toolbar icon.
  class FakeCanvas {
    constructor(w, h) { this.w = w; this.h = h; this.drawn = []; }
    getContext() {
      const drawn = this.drawn;
      return new Proxy({}, {get: (_, name) => name === 'getImageData' ? () => ({drawn: [...drawn], data: new Uint8ClampedArray(4)})
        : name === 'putImageData' ? () => {} : (...args) => { drawn.push(String(name)); }, set: () => true});
    }
  }
  const context = vm.createContext({URL, console, atob, btoa, crypto: webcrypto, chrome: api, WebSocket: Socket, navigator: {userAgent},
    OffscreenCanvas: FakeCanvas, createImageBitmap: async () => ({}), fetch: async () => ({blob: async () => ({})}),
    setTimeout: () => 1, clearTimeout() {}, setInterval: () => 1, clearInterval() {}});
  vm.runInContext(source('policy.js'), context);
  vm.runInContext(source('proxy.js'), context);
  vm.runInContext(source('files-page.js'), context);
  vm.runInContext(source('files.js'), context);
  vm.runInContext(source('favicon.js'), context);
  vm.runInContext(source('censor.js'), context);
  vm.runInContext(source('tab-content.js'), context);
  vm.runInContext(source('local-api.js'), context);
  vm.runInContext(source('signals.js'), context);
  vm.runInContext(source('background.js'), context);
  const ui = {id: 'test', url: 'chrome-extension://test/popup.html'};
  async function message(value, sender = ui) {
    if (value.type === 'share' && !value.urls) value.urls = Object.fromEntries(value.tabs.map(id => [id, tabs.get(id)?.url]));
    return new Promise(resolve => listeners.message(value, sender, resolve));
  }
  async function pair() {
    await message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
    const socket = sockets.at(-1); socket.onopen();
    socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600});
    return socket;
  }
  const flush = () => new Promise(resolve => setImmediate(resolve));
  return {listeners, allListeners, calls, sockets, tabs, message, pair, flush, api, menu, tabValues, nativePorts, context};
}

test('setup tab can manage sharing, but other extension pages cannot', async () => {
  const h = harness();
  const state = await h.message({type: 'state'}, {id: 'test', url: 'chrome-extension://test/popup.html?tab'});
  assert.equal(state.chromium, true);
  for (const url of ['chrome-extension://other/popup.html?tab', 'https://test/popup.html', 'chrome-extension://test/files.html']) {
    assert.ok((await h.message({type: 'state'}, {id: 'test', url})).error);
  }
});
test('loopback spellings cannot be shared', async () => {
  const h = harness(); await h.pair();
  for (const host of ['127.0.0.2', '127.1', '2130706433', 'localhost.', 'sub.localhost', '[::ffff:127.0.0.1]', '[::1]', '0.0.0.0']) {
    h.tabs.set(4, {id: 4, url: `http://${host}/`, incognito: false});
    assert.ok((await h.message({type: 'share', tabs: [4], control: true})).error, host);
  }
});
test('automation admits Playwright setup but rejects persistent code and unknown methods', () => {
  assert.ok(p.automationAllowed('Page.addScriptToEvaluateOnNewDocument', {source: '', worldName: 'utility'}));
  assert.equal(p.automationAllowed('Page.addScriptToEvaluateOnNewDocument', {source: 'steal()', worldName: 'utility'}), false);
  for (const method of ['Page.futureMethod', 'Network.getAllCookies', 'Network.loadNetworkResource', 'DOM.setFileInputFiles']) {
    assert.equal(p.automationAllowed(method, {}), false, method);
  }
  assert.equal(p.automationAllowed('Page.reload', {scriptToEvaluateOnLoad: 'steal()'}), false);
  assert.equal(p.relayAllowed('Page.reload', {scriptToEvaluateOnLoad: 'steal()'}, true), false);
  assert.ok(p.automationAllowed('Runtime.evaluate', {expression: 'document.title'}));
});
test('automation method lists stay identical in Rust and JavaScript', () => {
  const js = source('policy.js').split('const automationMethods = new Set([')[1].split(']);')[0];
  const rust = readFileSync(new URL('../src/extension.rs', import.meta.url), 'utf8').split('pub fn automation_allowed(')[1].split('/// A web page')[0];
  const names = text => [...new Set(text.match(/[A-Z][A-Za-z]+\.[A-Za-z]+/g))].sort();
  assert.deepEqual(names(js), names(rust));
});

test('only extension UI may grant tabs; private and daemon tabs are excluded', async () => {
  const h = harness(); await h.pair();
  const evil = await h.message({type: 'share', tabs: [1], control: true}, {id: 'test', url: 'https://one.example/', tab: {id: 1}});
  assert.ok(evil.error);
  for (const tab of [2, 3]) assert.ok((await h.message({type: 'share', tabs: [tab], control: true})).error);
  const state = await h.message({type: 'state'});
  assert.deepEqual(Array.from(state.tabs, t => t.id), [1, 4]);
  const stored = h.calls.filter(c => c[0] === 'store' && 'server' in c[1]);
  // (The pairing code never reaches storage; checked below.)
  assert.equal(stored.length, 1);
  assert.deepEqual(Object.keys(stored[0][1]).sort(), ['name', 'server']);
  assert.ok(stored.every(([, data]) => !JSON.stringify(data).includes('aaaa')));
  assert.ok(!h.sockets[0].url.href?.includes('aaaa'));
  assert.equal(h.sockets[0].sent[0].version, '0.3.1');
});
test('unshared and view-only tabs reject control locally even if the daemon asks', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  for (const tab of [1, 4]) s.receive({type: 'command', id: `request-${tab}`, tab, action: 'type', params: {text: 'no'}});
  await h.flush();
  // Sharing attaches the debugger for page events; nothing else may reach the tab.
  assert.equal(h.calls.filter(c => c[0] === 'script' || c[0] === 'cdp' && c[2] !== 'Page.enable').length, 0);
  assert.equal(s.sent.filter(c => c.type === 'result' && c.error).length, 2);
  s.receive({type: 'command', id: 'screen', tab: 1, action: 'screenshot', params: {method: 'Runtime.evaluate'}});
  await h.flush();
  assert.ok(h.calls.some(c => c[0] === 'cdp' && c[2] === 'Page.captureScreenshot'));
  assert.ok(!h.calls.some(c => c[2] === 'Runtime.evaluate'));
});
test('sharing follows the tab across sites and pauses on daemon pages', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  const go = url => { h.tabs.get(1).url = url; h.listeners.updated(1, {url}, h.tabs.get(1)); };
  go('https://elsewhere.example/'); await h.flush();
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Runtime.evaluate', params: {expression: '1'}});
  await h.flush();
  assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 1).result);
  go('https://daemon.example/'); await h.flush();
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 2, method: 'Page.captureScreenshot', params: {}});
  await h.flush();
  assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 2).error);
  h.listeners.cdpEvent({tabId: 1}, 'Page.screencastFrame', {data: 'dashboard'});
  assert.ok(!s.sent.some(c => c.type === 'cdp_event'));
  // Page events reveal the navigation before any frame of the new page.
  h.listeners.cdpEvent({tabId: 1}, 'Page.frameNavigated', {frame: {id: 'main', url: 'https://one.example/'}});
  h.listeners.cdpEvent({tabId: 1}, 'Page.screencastFrame', {data: 'page'});
  assert.equal(s.sent.filter(c => c.type === 'cdp_event' && c.method === 'Page.screencastFrame').length, 1);
});
test('protected navigation detaches automation before commit and safe tabs can reconnect', async () => {
  for (const url of ['https://daemon.example/', 'http://127.0.0.1:3001/']) {
    const h = harness(); const s = await h.pair();
    await h.message({type: 'share', tabs: [1], control: true});
    s.receive({type: 'cdp', automation: true, channel: 'pw', tab: 1, id: 1, method: 'Fetch.enable', params: {}});
    await h.flush();
    assert.ok(h.calls.some(c => c[0] === 'cdp' && c[2] === 'Fetch.enable'));
    h.listeners.beforeNavigate({tabId: 1, frameId: 0, url});
    // No tabs.onUpdated / frameNavigated has happened yet.
    assert.ok(h.calls.some(c => c[0] === 'detach' && c[1].tabId === 1));
    assert.ok(!(await h.message({type: 'state'})).tabs.some(t => t.id === 1));
    s.receive({type: 'cdp', automation: true, channel: 'pw', tab: 1, id: 2, method: 'Runtime.evaluate', params: {expression: 'document.cookie'}});
    await h.flush();
    assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 2).error);
    h.listeners.cdpEvent({tabId: 1}, 'Network.requestWillBeSent', {request: {url}});
    assert.ok(!s.sent.some(c => c.type === 'cdp_event' && c.method === 'Network.requestWillBeSent'));
    h.tabs.get(1).url = 'https://one.example/';
    h.listeners.committed({tabId: 1, frameId: 0});
    h.listeners.updated(1, {url: 'https://one.example/'}, h.tabs.get(1));
    s.receive({type: 'cdp', automation: true, channel: 'new', tab: 1, id: 3, method: 'Runtime.evaluate', params: {expression: '1'}});
    await h.flush();
    assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 3).result);
    assert.equal(h.calls.filter(c => c[0] === 'attach').length, 2);
  }
});

test('the live view relay enforces view-only grants locally', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  for (const [id, method, params] of [[1, 'Input.dispatchMouseEvent', {type: 'mousePressed', x: 1, y: 1}], [2, 'Page.navigate', {url: 'https://x.example/'}], [3, 'Target.createTarget', {}], [4, 'Page.startScreencast', {}]]) {
    s.receive({type: 'cdp', channel: 'view', tab: id === 4 ? 1 : 1, id, method, params});
  }
  s.receive({type: 'cdp', channel: 'view', tab: 4, id: 5, method: 'Page.startScreencast', params: {}});
  await h.flush();
  const result = id => s.sent.find(c => c.type === 'cdp_result' && c.id === id);
  for (const id of [1, 2, 3, 5]) assert.ok(result(id).error, `request ${id} must fail`);
  assert.ok(result(4).result);
  assert.ok(!h.calls.some(c => c[0] === 'cdp' && ['Input.dispatchMouseEvent', 'Page.navigate', 'Target.createTarget'].includes(c[2])));
});
test('debugger Cancel and Stop revoke locally; other detaches do not', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  h.listeners.detach({tabId: 1}, 'target_closed'); await h.flush();
  assert.equal((await h.message({type: 'state'})).tabs[0].shared, true);
  h.listeners.detach({tabId: 1}, 'canceled_by_user'); await h.flush();
  assert.equal((await h.message({type: 'state'})).tabs[0].shared, false);
  await h.message({type: 'share', tabs: [1], control: true});
  await h.message({type: 'stop'});
  assert.equal((await h.message({type: 'state'})).registration, null);
  assert.equal(s.readyState, 3);
});
test('new tabs join sharing while connected, with the last control choice', async () => {
  const h = harness(); await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  h.tabs.set(5, {id: 5, title: 'New', url: 'https://five.example/', incognito: false});
  h.listeners.created(h.tabs.get(5));
  h.tabs.set(6, {id: 6, title: 'Private', url: 'https://six.example/', incognito: true});
  h.listeners.created(h.tabs.get(6));
  const tabs = (await h.message({type: 'state'})).tabs;
  const added = tabs.find(t => t.id === 5);
  assert.equal(added.shared, true);
  assert.equal(added.control, true);
  assert.ok(!tabs.some(t => t.id === 6));
  await h.message({type: 'autoShare', enabled: false});
  h.tabs.set(7, {id: 7, title: 'Later', url: 'https://seven.example/', incognito: false});
  h.listeners.created(h.tabs.get(7));
  assert.equal((await h.message({type: 'state'})).tabs.find(t => t.id === 7).shared, false);
});
test('by default every shareable tab is shared once connected; control applies to all', async () => {
  const h = harness(false, {}); const s = await h.pair();
  await h.flush();
  const state = await h.message({type: 'state'});
  assert.equal(state.sharing.all, true);
  assert.deepEqual(state.tabs.filter(t => t.shared).map(t => t.id), [1, 4]);
  await h.message({type: 'setControl', control: true});
  assert.ok((await h.message({type: 'state'})).tabs.every(t => t.control));
  assert.equal(s.sent.filter(m => m.type === 'tabs').at(-1).can_open, true);
  // The first tab can be opened by a controller: tab 0, web pages only.
  s.receive({type: 'command', id: 'open', tab: 0, action: 'open', params: {url: 'https://new.example/'}});
  s.receive({type: 'command', id: 'file', tab: 0, action: 'open', params: {url: 'file:///etc/passwd'}});
  await h.flush();
  assert.ok(s.sent.find(m => m.id === 'open').result.tab);
  assert.ok(s.sent.find(m => m.id === 'file').error);
  // Off: no tab-less opening without control.
  await h.message({type: 'setControl', control: false});
  s.receive({type: 'command', id: 'denied', tab: 0, action: 'open', params: {url: 'https://x.example/'}});
  await h.flush();
  assert.ok(s.sent.find(m => m.id === 'denied').error);
});
test('a stale popup cannot share a replacement URL under its previous label', async () => {
  const h = harness(); await h.pair();
  const response = await h.message({type: 'share', tabs: [1], urls: {1: 'https://previous.example/'}, control: true});
  assert.ok(response.error);
  assert.equal((await h.message({type: 'state'})).tabs[0].shared, false);
});
test('a live view follows focus only when the owner enables it', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  assert.equal((await h.message({type: 'state'})).sharing.follow, false);
  let before = h.calls.filter(c => c[0] === 'update').length;
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Page.bringToFront', params: {}});
  await h.flush();
  assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 1).result);
  assert.equal(h.calls.filter(c => c[0] === 'update').length, before);
  await h.message({type: 'follow', enabled: true});
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 2, method: 'Page.bringToFront', params: {}});
  await h.flush();
  assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 2).result);
  assert.ok(h.calls.some(c => c[0] === 'update' && c[1] === 1 && c[2].active === true));
  await h.message({type: 'follow', enabled: false});
  before = h.calls.filter(c => c[0] === 'update').length;
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 3, method: 'Page.bringToFront', params: {}});
  await h.flush();
  assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 3).result);
  assert.equal(h.calls.filter(c => c[0] === 'update').length, before);
});
test('Firefox brings a shared background tab to its window\'s size before capturing', async () => {
  const h = harness(true); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  Object.assign(h.tabs.get(1), {active: false, width: 800, height: 1200});
  const front = {id: 77, windowId: h.tabs.get(1).windowId, active: true, width: 1700, height: 1200};
  h.api.tabs.query = async q => q.active ? [front] : [...h.tabs.values()];
  const warmed = [];
  h.api.tabs.warmup = async id => { warmed.push(id); Object.assign(h.tabs.get(1), {width: 1700}); };
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Page.startScreencast', params: {}});
  await h.flush(); await h.flush(); await h.flush();
  assert.deepEqual(warmed, [1]);
  const frame = s.sent.find(c => c.type === 'cdp_event' && c.method === 'Page.screencastFrame');
  assert.equal(frame.params.metadata.deviceWidth, 1700);
  assert.ok(!h.calls.some(c => c[0] === 'update' && c[2]?.active));
});
test('Firefox emulates the live view: pushed frames, flow control and input', async () => {
  const h = harness(true); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Page.startScreencast', params: {}});
  await h.flush(); await h.flush();
  const frame = s.sent.find(c => c.type === 'cdp_event' && c.method === 'Page.screencastFrame');
  assert.equal(frame.channel, 'view');
  assert.equal(frame.params.data, '/9jframe');
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 2, method: 'Input.insertText', params: {text: 'hi'}});
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 3, method: 'Target.createTarget', params: {}});
  await h.flush();
  assert.ok(h.calls.some(c => c[0] === 'script' && c[1].args?.[0] === 'type' && c[1].args[1].text === 'hi'));
  assert.ok(s.sent.find(c => c.type === 'cdp_result' && c.id === 3).error);
  s.receive({type: 'cdp_close', channel: 'view'});
  const captures = h.calls.filter(c => c[0] === 'capture').length;
  s.receive({type: 'cdp', channel: 'view', tab: 1, id: 4, method: 'Page.screencastFrameAck', params: {sessionId: 1}});
  await h.flush();
  assert.equal(h.calls.filter(c => c[0] === 'capture').length, captures);
});
test('Firefox detection does not depend on optional capture permissions', async () => {
  const h = harness(true);
  assert.equal((await h.message({type: 'state'})).chromium, false);
});
test('Firefox hover uses pointer input rather than the tab-move action', async () => {
  const h = harness(true); const socket = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  socket.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Input.dispatchMouseEvent', params: {type: 'mouseMoved', x: 20, y: 30}});
  await h.flush();
  assert.ok(h.calls.some(call => call[0] === 'script' && call[1].args?.[0] === 'pointerMove'));
  assert.ok(!socket.sent.find(message => message.type === 'cdp_result' && message.id === 1)?.error);
});
test('Firefox maps a zoomed page\'s view points to the page', async () => {
  const h = harness(true); const socket = await h.pair();
  h.api.tabs.getZoom = async () => 1.25;
  await h.message({type: 'share', tabs: [1], control: true});
  socket.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Input.dispatchMouseEvent', params: {type: 'mouseMoved', x: 125, y: 250}});
  await h.flush();
  const move = h.calls.find(call => call[0] === 'script' && call[1].args?.[0] === 'pointerMove');
  assert.ok(move);
  assert.deepEqual([move[1].args[1].x, move[1].args[1].y], [100, 200]);
});
test('revoking control while Firefox routes input prevents the edit', async () => {
  const h = harness(true); const socket = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  const executeScript = h.api.scripting.executeScript;
  let release;
  h.api.scripting.executeScript = async args => {
    if (args.func.toString().includes('__bdDomRoutes?.get(token)?.route')) {
      await new Promise(resolve => { release = resolve; });
    }
    return executeScript(args);
  };
  socket.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Input.insertText', params: {text: 'forbidden'}});
  await h.flush();
  assert.ok(release);
  await h.message({type: 'setControl', control: false});
  release(); await h.flush();
  assert.ok(socket.sent.find(message => message.type === 'cdp_result' && message.id === 1)?.error);
  assert.ok(!h.calls.some(call => call[0] === 'script' && call[1].args?.[0] === 'type'));
});
test('Firefox viewers share captures, and revocation discards an in-flight frame', async () => {
  const h = harness(true); const socket = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  let finish, count = 0;
  h.api.tabs.captureTab = async () => { count++; return new Promise(resolve => { finish = resolve; }); };
  for (const [id, channel] of [[1, 'first'], [2, 'second']]) {
    socket.receive({type: 'cdp', channel, tab: 1, id, method: 'Page.startScreencast', params: {}});
  }
  await h.flush();
  assert.equal(count, 1);
  finish('data:image/jpeg;base64,/9jfirst'); await h.flush();
  const frames = socket.sent.filter(message => message.method === 'Page.screencastFrame');
  assert.deepEqual(frames.map(message => message.channel).sort(), ['first', 'second']);
  socket.receive({type: 'cdp', channel: 'first', tab: 1, id: 3, method: 'Page.screencastFrameAck', params: {}});
  await h.flush();
  assert.equal(count, 2);
  await h.message({type: 'share', tabs: [], control: false});
  finish('data:image/jpeg;base64,/9jprivate'); await h.flush();
  assert.equal(socket.sent.filter(message => message.method === 'Page.screencastFrame').length, 2);
});
test('Firefox capture failures report status and recover on retry', async () => {
  const h = harness(true); const socket = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  h.api.tabs.captureTab = async () => { throw Error('Permission denied'); };
  socket.receive({type: 'cdp', channel: 'view', tab: 1, id: 1, method: 'Page.startScreencast', params: {}});
  await h.flush();
  assert.equal(socket.sent.find(message => message.method === 'Page.captureStatus').params.ok, false);
  h.api.tabs.captureTab = async () => 'data:image/jpeg;base64,/9jrecovered';
  socket.receive({type: 'cdp', channel: 'view', tab: 1, id: 2, method: 'Page.screencastFrameAck', params: {}});
  await h.flush();
  assert.equal(socket.sent.filter(message => message.method === 'Page.captureStatus').at(-1).params.ok, true);
});
test('extension and daemon CDP allowlists agree', () => {
  const rust = readFileSync(new URL('../src/extension.rs', import.meta.url), 'utf8');
  const rustMethods = new Set([...rust.slice(rust.indexOf('pub fn cdp_allowed'), rust.indexOf('fn web_url')).matchAll(/"([A-Z][A-Za-z]+\.[A-Za-z]+)"/g)].map(m => m[1]));
  const jsMethods = new Set([...source('policy.js').matchAll(/'([A-Z][A-Za-z]+\.[A-Za-z]+)'/g)].map(m => m[1]));
  assert.deepEqual(jsMethods, rustMethods);
});
test('the extension fills logins exactly as the daemon does', () => {
  const rust = readFileSync(new URL('../src/autofill.rs', import.meta.url), 'utf8');
  const raw = name => rust.match(new RegExp(`const ${name}: &str = r#"([\\s\\S]*?)"#;`))[1];
  // The extension takes rbw's fill-targets.js before its address check; the daemon at the top.
  const takeTargets = '  /*RBW_FILL_TARGETS*/\n  const rbwTargets = globalThis.rbwFillTargets;\n  delete globalThis.rbwFillTargets;\n';
  const body = raw('FILL').replace(takeTargets, '').replace('/*GUARD*/', raw('GUARD')).replaceAll('return JSON.stringify({ filled });', 'return { filled };').replace('(c) => {\n', '');
  assert.ok(source('background.js').includes(body), 'fillLogin in background.js drifted from FILL in src/autofill.rs');
});
test('the extension and live views share the passkey request and answer flow', () => {
  const extension = source('background.js');
  const liveView = readFileSync(new URL('../handoff.html', import.meta.url), 'utf8');
  for (const marker of ['__bdPasskeyRepair', '__bdPasskeyAnswer', 'allowCredentials', 'AbortError']) {
    assert.ok(extension.includes(marker) && liveView.includes(marker), `passkey flow is missing ${marker}`);
  }
});

test('passkey repair wraps later providers and falls back without asking twice', async () => {
  const declaration = source('background.js').match(/function passkeyHook\(\) \{[\s\S]*?\n\}/)[0];
  let nativeCalls = 0, providerCalls = 0, offers = 0;
  const credentials = {get: async () => { nativeCalls++; return 'native'; }};
  const context = vm.createContext({navigator: {credentials}, Date, Map, Math,
    location: {hostname: 'example.org'}, Uint8Array, ArrayBuffer,
    btoa: value => Buffer.from(value, 'binary').toString('base64'),
    setTimeout: () => 1, setInterval: () => 1, clearInterval() {}, DOMException});
  vm.runInContext(declaration + '; globalThis.hookSource = `(${passkeyHook.toString()})();`', context);
  vm.runInContext(context.hookSource, context);
  const old = credentials.get.bind(credentials);
  Object.defineProperty(credentials, 'get', {configurable: true, writable: false,
    value: async options => { providerCalls++; return old(options); }});
  context.__bdPasskeyRepair();
  const repaired = credentials.get;
  context.__bdPasskeyRepair();
  assert.equal(credentials.get, repaired, 'heartbeat must not stack wrappers');
  context.__bdPasskeyAlive = Date.now();
  context.__bdPasskey = payload => { offers++; context.__bdPasskeyAnswer(JSON.parse(payload).id, true); };
  const options = {publicKey: {challenge: new Uint8Array([1, 2, 3])}};
  assert.equal(await credentials.get(options), 'native');
  assert.equal(offers, 1);
  assert.equal(providerCalls, 1);
  assert.equal(nativeCalls, 1);
  context.__bdPasskeyAlive = 0;
  assert.equal(await credentials.get(options), 'native');
  assert.equal(offers, 1, 'unwatched requests must go straight to the provider');
  assert.equal(providerCalls, 2);
  assert.equal(nativeCalls, 2);
});

const proxyContext = vm.createContext({URL, btoa});
vm.runInContext(source('proxy.js'), proxyContext);
const {NodeProxy: np} = proxyContext;

test('the daemon proxy offer is checked, and the login names the proxy', () => {
  const offer = np.offer({port: 3128, password: 'abc123', proxies: [{id: 'node:a', name: 'a (node)'}]}, 'https://Daemon.example:8443');
  assert.deepEqual({...offer, proxies: offer.proxies.length}, {host: 'daemon.example', port: 3128, password: 'abc123', node: '', user: '', proxies: 1});
  assert.equal(np.offer({port: 1, password: 'x', node: 'fnuc'}, 'https://d.example').node, 'fnuc');
  assert.equal(np.offer({host: '[fd00::1]', port: 1, password: 'x'}, 'https://d.example').host, 'fd00::1');
  for (const bad of [null, {}, {port: 0, password: 'x'}, {port: 70000, password: 'x'}, {port: 1, password: ''}, {port: 1, password: 'a b'},
    {port: 1, password: 'x', host: 'a/b'}, {port: 1, password: 'x', host: 'evil.example\r\nX: y'},
    {port: 1, password: 'x', proxies: [{id: 'direct', name: 'x'}]}, {port: 1, password: 'x', proxies: [{id: '', name: 'x'}]},
    {port: 1, password: 'x', proxies: 'nope'}]) {
    assert.throws(() => np.offer(bad, 'https://d.example'), undefined, JSON.stringify(bad));
  }
  // The colon of an id would end the user name: it travels percent-encoded.
  assert.equal(np.identity({user: ''}, 'node:a'), 'node%3Aa');
  assert.equal(np.identity({user: 'abc-1'}, 'node:a'), 'abc-1');
  assert.equal(np.login('node%3Aa', 'pw'), 'Basic ' + btoa('node%3Aa:pw'));
  assert.equal(np.offer({port: 1, password: 'x', user: 'bad user'}, 'https://d.example').user, '');
});

test('local names and private networks never go through the proxy', () => {
  const daemons = ['daemon.example'];
  for (const host of ['localhost', 'printer', 'nas.local', 'a.localhost', '127.0.0.1', '10.1.2.3', '172.20.0.1', '192.168.1.1',
    '100.64.9.9', '169.254.1.1', '[::1]', 'fd00::5', 'fe80::1', 'daemon.example', 'DAEMON.example.']) {
    assert.equal(np.direct(host, daemons), true, host);
  }
  for (const host of ['example.com', '8.8.8.8', '172.32.0.1', '100.128.0.1', '11.0.0.1', '2001:db8::1']) {
    assert.equal(np.direct(host, daemons), false, host);
  }
  const rules = np.bypass(['daemon.example', 'daemon.example']);
  assert.ok(rules.includes('10.0.0.0/8') && rules.includes('<local>'));
  assert.equal(rules.filter(r => r === 'daemon.example').length, 1);
});

const plain = value => JSON.parse(JSON.stringify(value));
test('a paired browser routes through the proxy it picks, only while connected', async () => {
  const h = harness();
  const applied = [];
  h.api.proxy = {settings: {set: async value => { applied.push(['set', value]); }, clear: async () => { applied.push(['clear']); }}};
  await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
  const socket = h.sockets.at(-1); socket.onopen();
  socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600, origins: ['https://peer.example'],
    proxy: {port: 3128, password: 'secret-login', proxies: [{id: 'node:peer', name: 'peer (node)'}]}});
  await h.flush();
  let state = await h.message({type: 'state'});
  assert.deepEqual(plain(state.proxy.choices), [{id: 'node:peer', name: 'peer (node)'}]);
  assert.equal(state.proxy.selected, null);
  // The login stays out of everything the popup is handed.
  assert.doesNotMatch(JSON.stringify(state), /secret-login/);
  assert.equal(applied.some(([what]) => what === 'set'), false);

  assert.ok((await h.message({type: 'setProxy', id: 'node:nobody'})).error);
  assert.deepEqual(plain(await h.message({type: 'setProxy', id: 'node:peer'})), {ok: true});
  const [, set] = applied.findLast(([what]) => what === 'set');
  assert.deepEqual(plain(set.value.rules.singleProxy), {scheme: 'http', host: 'daemon.example', port: 3128});
  assert.ok(set.value.rules.bypassList.includes('peer.example') && set.value.rules.bypassList.includes('daemon.example'));
  assert.equal((await h.message({type: 'state'})).proxy.selected, 'node:peer');

  // The heartbeat refreshes the choices.
  socket.receive({type: 'heartbeat', proxies: [{id: 'node:other', name: 'other (node)'}]});
  await h.flush();
  assert.deepEqual(plain((await h.message({type: 'state'})).proxy.choices), [{id: 'node:other', name: 'other (node)'}]);

  // Leaving the daemon leaves the proxy: nothing else would answer for it.
  applied.length = 0;
  await h.message({type: 'stop'});
  await h.flush();
  assert.deepEqual(plain(applied.at(-1)), ['clear']);
  assert.equal((await h.message({type: 'state'})).proxy, null);
});

test('a daemon without a proxy offers none', async () => {
  const h = harness();
  await h.pair();
  assert.equal((await h.message({type: 'state'})).proxy, null);
});

for (const firefox of [false, true]) {
  test(`${firefox ? 'Firefox' : 'Chromium'} answers the proxy's login with the proxy's name and password`, async () => {
    const h = harness(firefox);
    let answer;
    h.api.webRequest = {onAuthRequired: {hasListener: () => false, addListener: listener => { answer = listener; }}};
    h.api.proxy = {settings: {set: async () => {}, clear: async () => {}}, onRequest: {hasListener: () => false, addListener() {}}};
    await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
    const socket = h.sockets.at(-1); socket.onopen();
    socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600,
      proxy: {port: 3128, password: 'pw123', proxies: [{id: 'node:peer', name: 'peer'}]}});
    await h.flush();
    await h.message({type: 'setProxy', id: 'node:peer'});
    const ask = details => firefox ? answer(details) : new Promise(resolve => answer(details, resolve));
    const proxy = {isProxy: true, challenger: {host: 'daemon.example', port: 3128}, requestId: '1'};
    assert.deepEqual(plain(await ask(proxy)), {authCredentials: {username: 'node%3Apeer', password: 'pw123'}});
    // Not offered again for a request the proxy refused, nor to another server.
    assert.deepEqual(plain(await ask(proxy)), {cancel: true});
    assert.deepEqual(plain(await ask({...proxy, requestId: '2', isProxy: false})), {});
    assert.deepEqual(plain(await ask({...proxy, requestId: '3', challenger: {host: 'evil.example', port: 3128}})), {});
  });
}

test('a daemon that issues the browser its login gets the pick over the connection, under a login that stays', async () => {
  const h = harness();
  let answer;
  h.api.webRequest = {onAuthRequired: {hasListener: () => false, addListener: listener => { answer = listener; }}};
  h.api.proxy = {settings: {set: async () => {}, clear: async () => {}}};
  await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
  const socket = h.sockets.at(-1); socket.onopen();
  socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600,
    proxy: {port: 3128, password: 'pw123', user: 'browser-1', proxies: [{id: 'node:a', name: 'a'}, {id: 'node:b', name: 'b'}]}});
  await h.flush();
  const picks = () => socket.sent.filter(m => m.type === 'proxy').map(m => m.choice);
  const ask = id => new Promise(resolve => answer({isProxy: true, challenger: {host: 'daemon.example', port: 3128}, requestId: id}, resolve));
  await h.message({type: 'setProxy', id: 'node:a'});
  assert.equal(plain(await ask('1')).authCredentials.username, 'browser-1');
  await h.message({type: 'setProxy', id: 'node:b'});
  assert.equal(plain(await ask('2')).authCredentials.username, 'browser-1');
  await h.message({type: 'setProxy', id: ''});
  assert.deepEqual(plain(picks()), [null, 'node:a', 'node:b', null]);
});

test('SOCKS answer names the proxy in the user', () => {
  const offer = {host: 'daemon.example', port: 3128, password: 'pw'};
  assert.deepEqual(plain(np.socks(offer, 'node:a')), {type: 'socks', host: 'daemon.example', port: 3128, username: 'node:a', password: 'pw', proxyDNS: true});
});

test('Firefox routes each tab by its own pick, and the tab menu sets it and shares the tab', async () => {
  const h = harness(true);
  let route;
  h.api.proxy = {onRequest: {hasListener: () => false, addListener: fn => { route = fn; }}};
  await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
  const socket = h.sockets.at(-1); socket.onopen();
  socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600, origins: ['https://daemon.example'],
    proxy: {port: 3128, password: 'pw', user: 'browser-1', node: 'fnuc', proxies: [{id: 'node:a', name: 'a (node)'}, {id: 'node:b', name: 'b (node)'}]}});
  await h.flush();
  await h.message({type: 'setProxy', id: 'node:a'});
  const to = (tabId, url = 'https://site.example/') => { const r = route({tabId, url}); return r === undefined ? undefined : plain(r); };
  assert.equal(to(1).username, 'node:a');
  assert.equal(to(1).type, 'socks');
  // A tab nobody picked for, with no browser-wide pick, is left to the others.
  await h.message({type: 'setProxy', id: ''});
  assert.equal(to(4), undefined);
  await h.message({type: 'setProxy', id: 'node:a'});
  // The menu: this daemon's own network, a proxy, none, and back to the default.
  const items = h.menu.created.map(o => o.id);
  assert.ok(items.includes('bd-share') && items.includes('bd-proxy:follow') && items.includes('bd-proxy:node:b'), items.join());
  assert.equal(h.menu.created.find(o => o.id === 'bd-proxy:direct').title, 'fnuc (this daemon)');
  const click = id => h.listeners.menuClicked({menuItemId: id}, {id: 1, url: 'https://one.example/'});
  click('bd-proxy:node:b'); await h.flush();
  assert.equal(to(1).username, 'node:b');
  assert.equal(to(4).username, 'node:a');
  click('bd-proxy:none'); await h.flush();
  assert.equal(to(1).type, 'direct');
  click('bd-proxy:direct'); await h.flush();
  assert.equal(to(1).username, 'direct');
  click('bd-proxy:follow'); await h.flush();
  assert.equal(to(1).username, 'node:a');
  // Local addresses and the daemon stay direct, whatever the pick.
  // (not answered at all, so another proxy extension or a direct connection decides)
  assert.equal(to(1, 'http://192.168.1.5/'), undefined);
  assert.equal(to(1, 'https://daemon.example/'), undefined);
  // The menu shows what is picked for the tab it opens on.
  click('bd-proxy:node:b'); await h.flush();
  h.menu.updated.length = 0;
  h.listeners.menuShown({contexts: ['tab']}, {id: 1, url: 'https://one.example/', incognito: false});
  assert.ok(h.menu.updated.some(([id, o]) => id === 'bd-proxy:node:b' && o.checked === true));
  assert.ok(h.menu.updated.some(([id, o]) => id === 'bd-proxy:follow' && o.checked === false));
  // Sharing and unsharing the tab.
  const shareChecked = () => h.menu.updated.filter(([id]) => id === 'bd-share').map(([, o]) => o.title === 'Stop sharing this tab').at(-1);
  assert.equal(h.menu.created.find(o => o.id === 'bd-share').title, 'Share this tab with browser-daemon');
  h.menu.updated.length = 0;
  h.listeners.menuShown({contexts: ['tab']}, {id: 1, url: 'https://one.example/', incognito: false});
  assert.equal(shareChecked(), false);
  click('bd-share'); await h.flush();
  h.menu.updated.length = 0;
  h.listeners.menuShown({contexts: ['tab']}, {id: 1, url: 'https://one.example/', incognito: false});
  assert.equal(shareChecked(), true);
  click('bd-share'); await h.flush();
  h.menu.updated.length = 0;
  h.listeners.menuShown({contexts: ['tab']}, {id: 1, url: 'https://one.example/', incognito: false});
  assert.equal(shareChecked(), false);
  // On the page's own menu as well.
  h.menu.updated.length = 0;
  h.listeners.menuShown({contexts: ['page']}, {id: 1, url: 'https://one.example/', incognito: false});
  assert.ok(h.menu.updated.some(([id]) => id === 'bd-share'));
  assert.ok(h.menu.created.every(o => o.contexts.includes('page') && o.contexts.includes('tab')));
  assert.ok(h.menu.created.find(o => o.id === 'bd-share').contexts.includes('action'));
  // The popup says which proxy the tab in front uses.
  h.tabs.get(1).active = true;
  const state = plain((await h.message({type: 'state'})).proxy);
  assert.equal(state.perTab, true);
});

test('the toolbar icon gets the proxy emblem for a tab that goes through a proxy, and loses it again', async () => {
  const h = harness(true);
  const icons = [];
  h.api.action.setIcon = async o => { icons.push(o); };
  h.api.proxy = {onRequest: {hasListener: () => false, addListener() {}}};
  await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
  const socket = h.sockets.at(-1); socket.onopen();
  socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600,
    proxy: {port: 3128, password: 'pw', user: 'browser-1', proxies: [{id: 'node:a', name: 'a'}]}});
  await h.flush();
  const emblem = o => o.imageData && Object.values(o.imageData).every(frame => frame.drawn.includes('arc') && frame.drawn.includes('stroke') && frame.drawn.filter(d => d === 'arc').length >= 2);
  const plain = o => o.imageData && Object.values(o.imageData).every(frame => !frame.drawn.includes('stroke'));
  // No pick: the plain icon.
  assert.ok(icons.filter(o => !('tabId' in o)).every(o => !o.imageData || plain(o) || !emblem(o)));
  // A tab picks a proxy: that tab's icon gets the emblem.
  icons.length = 0;
  h.listeners.menuClicked({menuItemId: 'bd-proxy:node:a'}, {id: 1, url: 'https://one.example/'});
  await h.flush();
  const forTab = icons.filter(o => o.tabId === 1).at(-1);
  assert.ok(forTab && emblem(forTab), 'emblem on the tab');
  // Back to the default: the tab's own icon is removed.
  icons.length = 0;
  h.listeners.menuClicked({menuItemId: 'bd-proxy:follow'}, {id: 1, url: 'https://one.example/'});
  await h.flush();
  assert.equal(icons.filter(o => o.tabId === 1).at(-1)?.imageData, null);
  // A browser-wide pick puts it on the icon itself.
  icons.length = 0;
  await h.message({type: 'setProxy', id: 'node:a'});
  await h.flush();
  const global = icons.filter(o => !('tabId' in o) && o.imageData).at(-1);
  assert.ok(global && emblem(global), 'emblem on the browser icon');
});

test('Chromium says so when another extension controls the proxy settings, and leaves them alone', async () => {
  const h = harness();
  const calls = [];
  h.api.proxy = {settings: {get: async () => ({levelOfControl: 'controlled_by_other_extensions'}), set: async () => { calls.push('set'); }, clear: async () => {}}};
  await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
  const socket = h.sockets.at(-1); socket.onopen();
  socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600,
    proxy: {port: 3128, password: 'pw', proxies: [{id: 'node:a', name: 'a'}]}});
  await h.flush();
  await h.message({type: 'setProxy', id: 'node:a'});
  assert.deepEqual(calls, []);
  assert.equal(plain((await h.message({type: 'state'})).proxy).blocked, true);
});

test('a tab keeps its own proxy over a restart: it is stored on the tab and read back', async () => {
  const offer = {port: 3128, password: 'pw', user: 'browser-1', proxies: [{id: 'node:a', name: 'a'}, {id: 'node:b', name: 'b'}]};
  const connect = async h => {
    h.api.proxy = {onRequest: {hasListener: () => false, addListener: fn => { h.route = fn; }}};
    await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
    const socket = h.sockets.at(-1); socket.onopen();
    socket.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600, proxy: offer});
    await h.flush();
  };
  const h = harness(true);
  await connect(h);
  const click = id => h.listeners.menuClicked({menuItemId: id}, {id: 1, url: 'https://one.example/'});
  click('bd-proxy:node:b'); await h.flush();
  assert.equal(h.tabValues.get('1:proxy'), 'node:b');
  click('bd-proxy:none'); await h.flush();
  assert.equal(h.tabValues.get('1:proxy'), 'none');
  click('bd-proxy:follow'); await h.flush();
  assert.equal(h.tabValues.has('1:proxy'), false);
  // After a restart (a new extension, the tab's value still on the tab).
  const again = harness(true);
  again.tabValues.set('1:proxy', 'node:b');
  again.tabValues.set('4:proxy', 'none');
  again.tabValues.set('3:proxy', 'node:gone');
  await connect(again);
  assert.equal(plain(again.route({tabId: 1, url: 'https://x.example/'})).username, 'node:b');
  assert.equal(plain(again.route({tabId: 4, url: 'https://x.example/'})).type, 'direct');
  // A pick for a proxy the daemon no longer offers is not restored.
  assert.equal(again.route({tabId: 3, url: 'https://x.example/'}), undefined);
});

test('the popup loads on Firefox for Android, which rejects the history and bookmarks permissions', async () => {
  const h = harness(true, {shareAll: false}, 'Mozilla/5.0 (Android 15; Mobile; rv:150.0) Gecko/150.0 Firefox/150.0');
  h.api.permissions.contains = async request => {
    if (request.permissions?.some(p => p === 'history' || p === 'bookmarks')) throw new TypeError('Type error for parameter permissions (Value "history" must either be one of ...)');
    return true;
  };
  const state = await h.message({type: 'state'});
  assert.equal(state.error, undefined);
  assert.equal(state.android, true);
  assert.equal(state.addressSuggestions, false);
  // Turning suggestions on there says no, instead of throwing a type error.
  assert.match((await h.message({type: 'addressSuggestions', enabled: true})).error, /Grant history and bookmark access first/);
});

test('Connect in the popup is the approval; a dashboard-started pairing still asks', async () => {
  // Requests are rate limited to one per five seconds, so each case has its own browser.
  function popupBrowser() {
    const h = harness();
    const session = {};
    h.api.storage.session = {get: async key => ({[key]: session[key]}), set: async data => Object.assign(session, data), remove: async key => { delete session[key]; }};
    Object.assign(h.api.scripting, {getRegisteredContentScripts: async () => [], registerContentScripts: async () => {}, unregisterContentScripts: async () => {}});
    return {h, session};
  }
  let {h, session} = popupBrowser();
  const dashboard = {id: 'test', frameId: 0, tab: {id: 9, windowId: 1}, url: 'https://daemon.example/'};
  const approve = () => h.message({type: 'dashboardPair', action: 'approve', code: 'b'.repeat(64), remember: true}, dashboard);

  // Without the popup's Connect, the dashboard's request waits for approval.
  assert.equal((await approve()).pending, true);
  assert.ok(session.dashboardPairing);
  assert.equal(h.sockets.length, 0);
  await h.message({type: 'rejectDashboard'});
  ({h, session} = popupBrowser());

  // A daemon the administrator did not list cannot be added from the popup.
  assert.match((await h.message({type: 'prepareDashboard', server: 'https://other.example', name: 'x', remember: true, control: true})).error, /administrator/);
  assert.equal(session.pairIntent, undefined);

  // After Connect, the same request pairs at once, with the popup's choices.
  assert.deepEqual(plain(await h.message({type: 'prepareDashboard', server: 'https://daemon.example', name: 'Laptop', remember: false, control: false})), {ok: true});
  assert.deepEqual(plain(await h.message({type: 'finishDashboard'})), {ok: true});
  assert.equal(session.pairIntent.name, 'Laptop');
  const answer = await approve();
  assert.equal(answer.connected, true, JSON.stringify(answer));
  assert.equal(session.pairIntent, undefined);
  assert.equal(session.dashboardPairing, undefined);
  const socket = h.sockets.at(-1); socket.onopen();
  await h.flush();
  assert.equal(socket.sent[0].name, 'Laptop');
  assert.equal(socket.sent[0].remember, false);
  assert.equal(socket.sent[0].code, 'b'.repeat(64));
});

// Tab hygiene: tabs a client opens are grouped, badged and cleaned up.
function groupMocks(h) {
  const log = {group: [], update: [], move: [], groups: []};
  h.api.tabs.group = async arg => { log.group.push(arg); const id = arg.groupId ?? 70 + log.groups.length; if (arg.groupId === undefined) log.groups.push({id, title: ''}); h.tabs.get(arg.tabIds[0]).groupId = id; return id; };
  h.api.tabs.ungroup = async id => { log.ungroup = id; };
  const query = h.api.tabs.query;
  h.api.tabs.query = async filter => (await query(filter)).filter(t => filter?.pinned === undefined || !!t.pinned === filter.pinned);
  h.api.tabGroups = {query: async ({title}) => log.groups.filter(g => title === undefined || g.title === title),
    update: async (id, props) => { log.update.push([id, props]); Object.assign(log.groups.find(g => g.id === id), props); },
    move: async (id, props) => { log.move.push([id, props]); }};
  return log;
}
function badgeMocks(h) {
  const badges = new Map();
  h.api.action.setBadgeText = async ({text, tabId}) => { if (tabId !== undefined) badges.set(tabId, text); };
  return badges;
}
for (const firefox of [false, true]) {
  test(`${firefox ? 'Firefox' : 'Chromium'}: a client's tabs open in the background, in one collapsed group that popups join`, async () => {
    const h = harness(firefox, {}); const groups = groupMocks(h); const s = await h.pair();
    h.tabs.get(4).pinned = true;
    await h.message({type: 'setControl', control: true});
    s.receive({type: 'command', id: 'a', tab: 0, action: 'open', params: {agent: true, url: 'https://new.example/'}});
    await h.flush(); await h.flush();
    assert.equal(h.calls.find(c => c[0] === 'create')[1].active, false);
    const first = s.sent.find(m => m.id === 'a').result.tab;
    assert.equal(JSON.stringify(groups.group.map(g => g.tabIds)), JSON.stringify([[first]]));
    assert.ok(groups.update.some(([, p]) => p.title === 'Agents' && p.collapsed === true));
    assert.equal(groups.move.length, 1);
    assert.equal(groups.move[0][1].index, 1, 'at the start, after the pinned tabs');
    // A second tab joins the existing group instead of starting another.
    s.receive({type: 'command', id: 'b', tab: 0, action: 'open', params: {agent: true, url: 'https://other.example/'}});
    await h.flush(); await h.flush();
    assert.equal(groups.group.length, 2);
    assert.equal(groups.group[1].groupId, groups.groups[0].id);
    assert.equal(groups.groups.length, 1);
    // A popup of an agent tab is the agent's too; one of a tab of the owner's is not.
    const popup = {id: 300, title: '', url: 'https://pop.example/', incognito: false, windowId: 1, openerTabId: first};
    const owned = {id: 301, title: '', url: 'https://pop2.example/', incognito: false, windowId: 1, openerTabId: 4};
    for (const tab of [popup, owned]) { h.tabs.set(tab.id, tab); h.listeners.created(tab); }
    await h.flush(); await h.flush();
    assert.ok(groups.group.some(g => g.tabIds[0] === 300));
    assert.ok(!groups.group.some(g => g.tabIds[0] === 301));
    // The owner drags a tab out of the group: it stays out.
    h.listeners.updated(first, {groupId: -1}, h.tabs.get(first));
    groups.group.length = 0;
    s.receive({type: 'command', id: 'c', tab: first, action: 'reload', params: {}});
    await h.flush();
    assert.equal(groups.group.length, 0);
  });
}
test('ordinary remote and local opens can share a named group without agent ownership', async () => {
  const session = {};
  const h = harness(false, {localApi: true}, '', session);
  const groups = groupMocks(h);
  const socket = await h.pair();
  await h.message({type: 'setControl', control: true});
  socket.receive({type: 'command', id: 'ordinary', tab: 0, action: 'open-tab', params: {url: 'https://plain.example/'}});
  socket.receive({type: 'command', id: 'named', tab: 0, action: 'open-tab', params: {url: 'https://named.example/', tab_group: 'Research'}});
  await h.flush(); await h.flush();
  const plain = socket.sent.find(m => m.id === 'ordinary').result.tab;
  const grouped = socket.sent.find(m => m.id === 'named').result.tab;
  assert.equal(h.tabs.get(plain).groupId, undefined);
  const group = h.tabs.get(grouped).groupId;
  assert.equal(groups.groups[0].title, 'Research');
  const port = h.nativePorts.find(p => p.name === LOCAL_HOST);
  port.receive({type: 'command', id: 33, action: 'open-tab', url: 'https://local.example/', tab_group: 'Research'});
  await h.flush(); await h.flush();
  const reply = port.posted.find(m => m.id === 33);
  assert.equal(reply.ok, true, reply.error);
  assert.equal(h.tabs.get(reply.tab).groupId, group);
  assert.deepEqual(session.agentTabs ?? {}, {});
});

test('Firefox opens tabs in a named container; unknown names and Chromium fail', async () => {
  const h = harness(true, {localApi: true});
  h.api.contextualIdentities = {query: async () => [
    {name: 'Personal', cookieStoreId: 'firefox-container-1'},
    {name: 'Work', cookieStoreId: 'firefox-container-2'},
  ]};
  const socket = await h.pair();
  await h.message({type: 'setControl', control: true});
  socket.receive({type: 'command', id: 'work', tab: 0, action: 'open-tab', params: {url: 'https://work.example/', container: 'work'}});
  socket.receive({type: 'command', id: 'store', tab: 0, action: 'open', params: {url: 'https://p.example/', container: 'firefox-container-1', agent: true}});
  socket.receive({type: 'command', id: 'none', tab: 0, action: 'open-tab', params: {url: 'https://x.example/', container: 'Shopping'}});
  await h.flush(); await h.flush();
  const creates = h.calls.filter(c => c[0] === 'create').map(c => c[1]);
  assert.equal(creates.find(c => c.url === 'https://work.example/').cookieStoreId, 'firefox-container-2');
  assert.equal(creates.find(c => c.url === 'https://p.example/').cookieStoreId, 'firefox-container-1');
  assert.ok(!creates.some(c => c.url === 'https://x.example/'), 'no tab for an unknown container');
  assert.match(socket.sent.find(m => m.id === 'none').error, /No container named "Shopping" \(available: Personal, Work\)/);
  // The local tab API (browser-daemon tabs open --container).
  const port = h.nativePorts.find(p => p.name === LOCAL_HOST);
  port.receive({type: 'command', id: 34, action: 'open', url: 'https://local.example/', container: 'Personal'});
  await h.flush(); await h.flush();
  assert.equal(port.posted.find(m => m.id === 34).ok, true);
  assert.equal(h.calls.filter(c => c[0] === 'create').at(-1)[1].cookieStoreId, 'firefox-container-1');

  const c = harness(false, {});
  const chromium = await c.pair();
  await c.message({type: 'setControl', control: true});
  chromium.receive({type: 'command', id: 'ctr', tab: 0, action: 'open-tab', params: {url: 'https://x.example/', container: 'Work'}});
  await c.flush(); await c.flush();
  assert.match(chromium.sent.find(m => m.id === 'ctr').error, /Firefox only/);
  assert.ok(!c.calls.some(call => call[0] === 'create'));
});

test('a requested foreground open activates the new tab and focuses its window', async () => {
  const h = harness(false, {});
  h.api.windows = {update: async (...args) => h.calls.push(['window', ...args])};
  const socket = await h.pair();
  await h.message({type: 'setControl', control: true});
  for (const [id, activate] of [['background', false], ['foreground', true]]) {
    socket.receive({type: 'command', id, tab: 0, action: 'open-tab', params: {url: 'https://new.example/', activate}});
    await h.flush(); await h.flush();
    const tab = socket.sent.find(m => m.id === id).result.tab;
    assert.equal(h.calls.some(c => c[0] === 'update' && c[1] === tab && c[2].active), activate);
  }
  assert.equal(h.calls.filter(c => c[0] === 'window' && c[2].focused).length, 1);
});

test('without the tab group API tabs still open, ungrouped', async () => {
  const h = harness(false, {}); const s = await h.pair();
  await h.message({type: 'setControl', control: true});
  s.receive({type: 'command', id: 'a', tab: 0, action: 'open', params: {agent: true, url: 'https://new.example/'}});
  await h.flush(); await h.flush();
  assert.ok(s.sent.find(m => m.id === 'a').result.tab);
});
test('signals: a tab playing sound and a meeting, never from private windows', () => {
  const {context} = harness();
  const signals = context.bdSignals.derive([
    {id: 1, url: 'https://meet.jit.si/standup', title: 'Standup', incognito: false},
    {id: 2, url: 'https://music.example/x', title: 'Song', audible: true, incognito: false},
    {id: 3, url: 'https://secret.example/', title: 'Secret', audible: true, active: true, incognito: true},
    {id: 4, url: 'https://muted.example/', title: 'Muted', audible: true, active: true, mutedInfo: {muted: true}, incognito: false},
  ]);
  assert.equal(signals.media.on, true);
  assert.equal(signals.media.attributes.title, 'Song');
  assert.equal(signals.media.attributes.site, 'music.example');
  assert.equal(signals.meeting.on, true);
  assert.equal(signals.meeting.attributes.provider, 'jitsi');
  const quiet = context.bdSignals.derive([{id: 3, url: 'https://zoom.us/wc/1/join', audible: true, incognito: true}]);
  assert.equal(quiet.media.on, false);
  assert.equal(quiet.meeting.on, false);
});
test('signal rules from the policy match the title or the URL', async () => {
  const {context} = harness(false, {shareAll: false, managed: {signalRules: [
    {name: 'pp', match: 'naughty'}, {name: 'docs', url: '^https://docs\\.', title: 'guide'},
    {name: 'Bad Name', match: 'x'}, {name: 'media', match: 'x'}, {name: 'broken', match: '('}]}});
  await context.bdSignals.setEnabled(true);
  const signals = JSON.parse(JSON.stringify(context.bdSignals.derive([
    {id: 1, url: 'https://example.org/naughty', title: 'Hi', incognito: false},
    {id: 2, url: 'https://docs.example/a', title: 'A Guide', incognito: false},
    {id: 3, url: 'https://docs.example/b', title: 'News', incognito: false},
    {id: 4, url: 'https://x.example/', title: 'Naughty', incognito: true},
  ])));
  assert.deepEqual(signals.pp, {on: true, attributes: {count: 1}});
  assert.deepEqual(signals.docs, {on: true, attributes: {count: 1}});
  assert.deepEqual(Object.keys(signals).sort(), ['docs', 'media', 'meeting', 'pp']);
});
test('signals go only to daemons that announce them, and only when enabled', async () => {
  const older = harness(false, {shareAll: false, signals: true});
  const socket = await older.pair();
  await older.flush();
  assert.ok(!socket.sent.some(m => m.type === 'signals'));

  const h = harness(false, {shareAll: false, signals: true});
  await h.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
  const current = h.sockets.at(-1); current.onopen();
  current.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600, signals: true});
  await h.flush();
  await h.flush();
  const sent = current.sent.filter(m => m.type === 'signals');
  assert.equal(sent.length, 1);
  assert.deepEqual(Object.keys(sent[0].signals).sort(), ['media', 'meeting']);

  const off = harness(false, {shareAll: false});
  await off.message({type: 'connect', server: 'https://daemon.example', code: 'a'.repeat(64), name: 'Test browser'});
  const plain = off.sockets.at(-1); plain.onopen();
  plain.receive({type: 'registered', id: 'node', expires_at: Math.floor(Date.now() / 1000) + 600, signals: true});
  await off.flush();
  assert.ok(!plain.sent.some(m => m.type === 'signals'));
});
const LOCAL_HOST = 'dev.pschmitt.browser_daemon_local';
test('the local tab API is off until enabled', async () => {
  const h = harness();
  await h.flush();
  assert.equal(h.nativePorts.filter(port => port.name === LOCAL_HOST).length, 0);
  assert.equal((await h.message({type: 'state'})).localApi.enabled, false);
});
test('the local tab API sends a hello and the tabs, private ones marked', async () => {
  const h = harness(false, {shareAll: false, localApi: true});
  await h.flush();
  await h.flush();
  const port = h.nativePorts.find(p => p.name === LOCAL_HOST);
  assert.ok(port);
  const [hello, snapshot] = port.posted;
  assert.equal(hello.type, 'hello');
  assert.equal(hello.browser, 'chromium');
  assert.ok(hello.profile);
  assert.equal(hello.extension, '0.3.1');
  assert.equal(snapshot.type, 'snapshot');
  assert.deepEqual(snapshot.tabs.map(t => t.id), [1, 2, 3, 4]);
  assert.equal(snapshot.tabs.find(t => t.title === 'Private').private, true);
  assert.equal(snapshot.tabs.find(t => t.id === 1).private, false);
});
test('the local tab API runs commands, private windows included', async () => {
  const h = harness(false, {shareAll: false, localApi: true});
  await h.flush();
  await h.flush();
  const port = h.nativePorts.find(p => p.name === LOCAL_HOST);
  port.posted.length = 0;
  port.receive({type: 'command', id: 1, action: 'activate', tab: 1});
  port.receive({type: 'command', id: 2, action: 'close', tab: 2});
  port.receive({type: 'command', id: 3, action: 'open', url: 'javascript:alert(1)'});
  port.receive({type: 'command', id: 4, action: 'open', url: 'https://new.example/'});
  await h.flush();
  await h.flush();
  const byId = Object.fromEntries(port.posted.filter(m => m.type === 'result').map(m => [m.id, m]));
  assert.equal(byId[1].ok, true);
  assert.ok(h.calls.some(c => c[0] === 'update' && c[1] === 1));
  assert.equal(byId[2].ok, true);
  assert.ok(!h.tabs.has(2));
  assert.equal(byId[3].ok, false);
  assert.equal(byId[4].ok, true);
  assert.ok(Number.isSafeInteger(byId[4].tab));
});
test('the local tab API force-closes past a beforeunload confirmation on Chromium', async () => {
  const h = harness(false, {shareAll: false, localApi: true});
  await h.flush();
  await h.flush();
  const port = h.nativePorts.find(p => p.name === LOCAL_HOST);
  port.posted.length = 0;
  port.receive({type: 'command', id: 1, action: 'close', tab: 4, force: true});
  await h.flush();
  await h.flush();
  const result = port.posted.find(m => m.type === 'result' && m.id === 1);
  assert.equal(result.ok, true, result.error);
  assert.ok(!h.tabs.has(4));
  assert.ok(h.calls.some(c => c[0] === 'attach' && c[1].tabId === 4));
  assert.ok(h.calls.some(c => c[0] === 'cdp' && c[1].tabId === 4 && c[2] === 'Page.enable'));
  const fire = (tabId, params) => { for (const fn of h.allListeners.cdpEvent) fn({tabId}, 'Page.javascriptDialogOpening', params); };
  fire(4, {type: 'beforeunload'});
  fire(4, {type: 'alert'});
  fire(1, {type: 'beforeunload'});
  const accepted = h.calls.filter(c => c[0] === 'cdp' && c[2] === 'Page.handleJavaScriptDialog');
  assert.deepEqual(accepted.map(c => [c[1].tabId, c[3].accept]), [[4, true]]);
  // Without force: no debugger.
  h.calls.length = 0;
  port.receive({type: 'command', id: 2, action: 'close', tab: 3});
  await h.flush();
  assert.ok(!h.tabs.has(3));
  assert.ok(!h.calls.some(c => c[0] === 'attach'));
});
test('the local tab API reads text, screenshots and (Firefox: raster) PDFs, private tabs too', async () => {
  const h = harness(true, {shareAll: false, localApi: true});
  const executeScript = h.api.scripting.executeScript;
  h.api.scripting.executeScript = async args => (args.func.toString().includes('scrollHeight')
    ? [{frameId: 0, result: [800, 1200]}] : executeScript(args));
  await h.flush();
  await h.flush();
  const port = h.nativePorts.find(p => p.name === LOCAL_HOST);
  port.posted.length = 0;
  port.receive({type: 'command', id: 1, action: 'content', tab: 1, kind: 'text'});
  port.receive({type: 'command', id: 2, action: 'content', tab: 1, kind: 'screenshot'});
  port.receive({type: 'command', id: 3, action: 'content', tab: 2, kind: 'text'});
  port.receive({type: 'command', id: 4, action: 'content', tab: 1, kind: 'pdf'});
  await h.flush();
  await h.flush();
  const byId = Object.fromEntries(port.posted.filter(m => m.type === 'result').map(m => [m.id, m]));
  assert.equal(byId[1].ok, true);
  assert.equal(byId[1].content.kind, 'text');
  assert.equal(byId[2].ok, true);
  assert.ok(byId[2].content.data);
  assert.equal(byId[3].ok, true);
  // Firefox: the page captured into a one-page PDF.
  assert.equal(byId[4].ok, true, byId[4].error);
  assert.equal(byId[4].content.raster, true);
  const pdf = Buffer.from(byId[4].content.data, 'base64').toString('latin1');
  assert.match(pdf, /^%PDF-1\.4/);
  assert.match(pdf, /MediaBox\[0 0 600\.00 900\.00\]/);
  assert.match(pdf, /\/Width 800\/Height 1200/);
  const xref = Number(pdf.match(/startxref\n(\d+)/)[1]);
  assert.equal(pdf.slice(xref, xref + 4), 'xref');
});
test('the group setting turns grouping off', async () => {
  const h = harness(false, {agentGroup: false}); const groups = groupMocks(h); const s = await h.pair();
  await h.message({type: 'setControl', control: true});
  s.receive({type: 'command', id: 'a', tab: 0, action: 'open', params: {agent: true, url: 'https://new.example/'}});
  await h.flush(); await h.flush();
  assert.equal(groups.group.length, 0);
  const state = await h.message({type: 'state'});
  assert.equal(state.sharing.agentGroup, false);
  assert.equal(state.sharing.agentIdle, 10);
  await h.message({type: 'agentIdle', minutes: 30});
  assert.equal((await h.message({type: 'state'})).sharing.agentIdle, 30);
  assert.ok((await h.message({type: 'agentIdle', minutes: 7})).error);
});
test('idle agent tabs close; tabs in use, the owner\'s and "never" stay', async () => {
  const session = {agentTabs: {1: {touch: 1, group: null}, 4: {touch: 1, group: null}, 99: {touch: 1, group: null}}};
  const h = harness(false, {}, '', session);
  h.tabs.set(5, {id: 5, title: 'Owner', url: 'https://five.example/', incognito: false});
  h.tabs.get(4).active = true;
  const sweep = async () => { h.listeners.alarm({name: 'agent-sweep'}); await h.flush(); await h.flush(); };
  await h.message({type: 'agentIdle', minutes: 0});
  await sweep();
  assert.ok(h.tabs.has(1), 'never closes');
  await h.message({type: 'agentIdle', minutes: 10});
  await sweep();
  assert.ok(!h.tabs.has(1), 'idle tab closes');
  assert.ok(h.tabs.has(4), 'a tab in front stays');
  assert.ok(h.tabs.has(5), 'the owner\'s tab stays');
  assert.equal(Object.keys(session.agentTabs).join(), '4', 'closed and vanished tabs are forgotten');
});
test('a tab with a running command, a live view or a recording is not idle', async () => {
  const session = {agentTabs: {1: {touch: 1, group: null}, 4: {touch: 1, group: null}}};
  const h = harness(false, {}, '', session); const s = await h.pair();
  await h.message({type: 'share', tabs: [1, 4], control: true});
  h.api.debugger.sendCommand = () => new Promise(() => {});
  s.receive({type: 'command', id: 'long', tab: 1, action: 'screenshot', params: {}});
  s.receive({type: 'cdp', channel: 'view', tab: 4, id: 1, method: 'Page.enable', params: {}});
  await h.flush(); await h.flush();
  h.listeners.alarm({name: 'agent-sweep'}); await h.flush(); await h.flush();
  assert.ok(h.tabs.has(1) && h.tabs.has(4));
});
test('the badge says ON (red with control, green view only) and RUN, and clears when unshared', async () => {
  const h = harness(false, {}); const badges = badgeMocks(h); const colors = new Map();
  h.api.action.setBadgeBackgroundColor = async ({color, tabId}) => { if (tabId !== undefined) colors.set(tabId, color); };
  const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  await h.flush();
  assert.equal(badges.get(1), 'ON'); assert.equal(colors.get(1), '#16a34a');
  await h.message({type: 'setControl', control: true});
  assert.equal(colors.get(1), '#e11d48');
  h.api.debugger.sendCommand = () => new Promise(() => {});
  s.receive({type: 'command', id: 'long', tab: 1, action: 'screenshot', params: {}});
  await h.flush(); await h.flush();
  assert.equal(badges.get(1), 'RUN');
  // Taking the tab back ends the command at once and clears the badge.
  await h.message({type: 'share', tabs: [], control: true});
  assert.equal(badges.get(1), '');
  assert.equal(s.sent.filter(m => m.id === 'long').length, 1);
  assert.ok(s.sent.find(m => m.id === 'long').error);
  assert.ok(h.calls.some(c => c[0] === 'detach' && c[1].tabId === 1));
});
test('a navigation that resets the tab\'s badge gets it back', async () => {
  const h = harness(false, {}); const badges = badgeMocks(h); await h.pair();
  await h.message({type: 'share', tabs: [1], control: false}); await h.flush();
  badges.set(1, '');
  h.listeners.updated(1, {status: 'loading'}, h.tabs.get(1)); await h.flush();
  assert.equal(badges.get(1), 'ON');
});
for (const firefox of [false, true]) {
  test(`${firefox ? 'Firefox' : 'Chromium'}: the shortcut and the menu share and take back the tab in front`, async () => {
    const h = harness(firefox, {shareAll: false}); const groups = groupMocks(h); const s = await h.pair();
    h.tabs.get(1).active = true;
    await h.message({type: 'setControl', control: true});
    h.listeners.shortcut('toggle-share-tab', h.tabs.get(1)); await h.flush(); await h.flush();
    assert.equal((await h.message({type: 'state'})).currentTab.shared, true);
    assert.equal(s.sent.filter(m => m.type === 'tabs').at(-1).tabs.some(t => t.id === 1 && t.control), true);
    // A command in flight ends with the share.
    h.api.debugger.sendCommand = () => new Promise(() => {});
    h.api.scripting.executeScript = () => new Promise(() => {});
    s.receive({type: 'command', id: 'long', tab: 1, action: firefox ? 'snapshot' : 'screenshot', params: {}});
    await h.flush(); await h.flush();
    h.listeners.shortcut('toggle-share-tab', h.tabs.get(1)); await h.flush(); await h.flush();
    assert.equal((await h.message({type: 'state'})).currentTab.shared, false);
    assert.ok(s.sent.find(m => m.id === 'long').error);
    if (!firefox) assert.ok(h.calls.some(c => c[0] === 'detach' && c[1].tabId === 1));
    // The popup's toggle does the same.
    await h.message({type: 'shareTab', tab: 1, enabled: true});
    assert.equal((await h.message({type: 'state'})).currentTab.shared, true);
    await h.message({type: 'shareTab', tab: 1, enabled: false});
    assert.equal((await h.message({type: 'state'})).currentTab.shared, false);
    // Not paired: nothing to toggle, and the shortcut says so instead of throwing.
    assert.equal(groups.group.length, 0);
  });
}
test('Chromium has a share entry in the page and toolbar menus that follows the tab in front', async () => {
  const h = harness(false, {shareAll: false}, '', {}, true);
  await h.flush();
  const entry = h.menu.created.find(o => o.id === 'bd-share');
  assert.equal(entry.title, 'Share this tab with browser-daemon');
  assert.equal(entry.enabled, false, 'nothing to share before pairing');
  assert.equal(entry.contexts.join(), 'page,action');
  assert.ok(!h.menu.created.some(o => o.id.startsWith('bd-proxy')), 'the per-tab proxy menu stays Firefox only');
  await h.pair();
  h.tabs.get(1).active = true;
  h.menu.updated.length = 0;
  h.listeners.activated({tabId: 1}); await h.flush(); await h.flush();
  assert.deepEqual(JSON.parse(JSON.stringify(h.menu.updated.at(-1))), ['bd-share', {title: 'Share this tab with browser-daemon', enabled: true}]);
  h.listeners.menuClicked({menuItemId: 'bd-share'}, h.tabs.get(1)); await h.flush(); await h.flush();
  assert.equal((await h.message({type: 'state'})).currentTab.shared, true);
  assert.equal(h.menu.updated.at(-1)[1].title, 'Stop sharing this tab');
  h.listeners.menuClicked({menuItemId: 'bd-share'}, h.tabs.get(1)); await h.flush(); await h.flush();
  assert.equal((await h.message({type: 'state'})).currentTab.shared, false);
});

// Censored screenshots: the pure parts, then the worker's handling.
const censorContext = vm.createContext({});
vm.runInContext(source('censor.js'), censorContext);
const {NodeCensor: censor} = censorContext;
const plain2 = value => JSON.parse(JSON.stringify(value));
test('censor categories turn into selectors and hints', () => {
  assert.equal(censor.plan(undefined), null);
  assert.equal(censor.plan([]), null);
  for (const bad of [['password'], 'passwords', [1], ['passwords', 'x']]) assert.throws(() => censor.plan(bad));
  assert.deepEqual(plain2(censor.plan(['emails', 'passwords', 'passwords']).categories), ['passwords', 'emails']);
  assert.deepEqual(plain2(censor.selectors(['passwords'])), ['input[type=password]']);
  assert.deepEqual(plain2(censor.selectors(['cards', 'otp'])), ['[autocomplete^=cc-]', '[autocomplete=one-time-code]']);
  assert.deepEqual(plain2(censor.selectors(['inputs', 'secrets', 'emails'])), []);
  for (const hint of ['cardnumber', 'card_number', 'cc-number', 'ccnum', 'cvc', 'CVV2', 'expiry', 'exp-date', 'security code', 'credit card']) assert.ok(censor.cardHint(hint), hint);
  for (const hint of ['username', 'search', 'accept', 'description', '']) assert.ok(!censor.cardHint(hint), hint);
  for (const hint of ['otp', 'totp_code', 'code', 'verification code', '2fa', 'mfa-token', 'sms-code']) assert.ok(censor.otpHint(hint), hint);
  for (const hint of ['zipcode', 'username', 'barcode', '']) assert.ok(!censor.otpHint(hint), hint);
});
test('censor secrets: only strings of four or more characters, matched anywhere in the text', () => {
  const secrets = censor.plan(['secrets'], ['abc', 'hunter2!', 7, null, '', 'hunter2!', 'x'.repeat(2000), 'tokentoken']).secrets;
  assert.deepEqual(plain2(secrets), ['hunter2!', 'tokentoken']);
  assert.equal(censor.plan(['secrets']).secrets.length, 0);
  assert.ok(censor.hasSecret('my password is hunter2! ok', secrets));
  assert.ok(!censor.hasSecret('my password is hunter2', secrets));
  assert.ok(!censor.hasSecret('abc', secrets) && !censor.hasSecret('', secrets) && !censor.hasSecret(null, secrets));
  assert.ok(!censor.hasSecret('anything', []));
  for (const text of ['a@b.co', 'Mail Jane.Doe+x@example.org now', 'x@sub.example.co.uk']) assert.ok(censor.hasEmail(text), text);
  for (const text of ['at@', '@example.org', 'a@b', 'no email here', '']) assert.ok(!censor.hasEmail(text), text);
});
for (const firefox of [false, true]) {
  test(`${firefox ? 'Firefox' : 'Chromium'}: a censored screenshot draws, captures and cleans up, or fails closed`, async () => {
    const h = harness(firefox, {shareAll: false});
    if (firefox) { h.api.tabs.captureTab = async () => { h.calls.push(['capture']); return 'data:image/jpeg;base64,/9jframe'; }; }
    const s = await h.pair();
    await h.message({type: 'share', tabs: [1], control: false});
    const order = []; let frames = [{frameId: 0, result: {n: 3}}, {frameId: 7, result: {n: 2}}];
    h.api.webNavigation.getAllFrames = async () => [{frameId: 0, url: 'https://one.example/'}, {frameId: 7, url: 'https://pay.example/'}, {frameId: 9, url: 'chrome-error://x'}];
    h.api.scripting.executeScript = async args => {
      order.push(args.files ? 'inject' : args.func.toString().includes('apply') ? 'apply' : 'remove');
      if (args.files) return [];
      if (args.func.toString().includes('apply')) { h.last = args; if (frames === 'throw') throw new Error('Cannot access contents of the page'); return frames; }
      return [];
    };
    const originalSend = h.api.debugger.sendCommand;
    h.api.debugger.sendCommand = async (...args) => { if (args[1] === 'Page.captureScreenshot') order.push('capture'); return originalSend(...args); };
    if (firefox) { const capture = h.api.tabs.captureTab; h.api.tabs.captureTab = async (...args) => { order.push('capture'); return capture(...args); }; }
    const run = async (id, params) => { s.receive({type: 'command', id, tab: 1, action: 'screenshot', params}); await h.flush(); await h.flush(); await h.flush(); return s.sent.find(m => m.id === id); };
    const ok = await run('ok', {censor: ['passwords', 'secrets'], secrets: ['hunter2!', 'abc']});
    assert.equal(ok.error, undefined);
    assert.equal(ok.result.censored, true);
    assert.equal(ok.result.masked, 5);
    assert.equal(order.join(), 'inject,apply,capture,remove');
    assert.equal(JSON.stringify(plain2(h.last.args)), JSON.stringify([{categories: ['passwords', 'secrets'], secrets: ['hunter2!']}]));
    assert.ok(!JSON.stringify(ok).includes('hunter2'));
    // No censor, or an empty list: the plain screenshot.
    for (const [id, params] of [['plain', {}], ['empty', {censor: []}]]) {
      order.length = 0;
      const r = await run(id, params);
      assert.equal(r.result.censored, undefined);
      assert.equal(order.join(), 'capture');
    }
    // A frame the extension could not reach: no picture, and the boxes still come off.
    for (const [id, result] of [['missing', [{frameId: 0, result: {n: 1}}]], ['error', [{frameId: 0, result: {n: 1}}, {frameId: 7, error: {message: 'secret hunter2!'}}]], ['none', 'throw']]) {
      order.length = 0; frames = result;
      const r = await run(id, {censor: ['inputs'], secrets: ['hunter2!']});
      assert.equal(r.result, undefined);
      assert.equal(r.error, 'Could not censor this page; no screenshot taken.');
      assert.ok(!order.includes('capture'), id);
      assert.equal(order.at(-1), 'remove');
    }
    order.length = 0;
    const bad = await run('bad', {censor: ['everything']});
    assert.match(bad.error, /no screenshot taken/);
    assert.equal(order.length, 0);
    // The reply never carries the secrets, whatever happened.
    assert.ok(!JSON.stringify(s.sent).includes('hunter2'));
  });
}

test('switching back while a popup connects eventually connects the opener', async () => {
  const html = readFileSync(new URL('../handoff.html', import.meta.url), 'utf8');
  const start = html.indexOf('function enqueue(work)');
  const end = html.indexOf('addEventListener("popstate"', start);
  assert.ok(start >= 0 && end > start);

  let finishPopup, popupStarted;
  const popupConnecting = new Promise(resolve => { popupStarted = resolve; });
  const popupReady = new Promise(resolve => { finishPopup = resolve; });
  const attached = [];
  const noop = () => {};
  const context = vm.createContext({
    busy: Promise.resolve(), tabRequest: 0, activeTabRequest: 0, pageId: 'opener', frameSeq: 0, drawnSeq: 0,
    URL, location: {href: 'https://test.invalid/handoff?page=opener'}, history: {pushState: noop},
    document: {}, E: {urlInput: {}, view: {}}, ctx: {clearRect: noop},
    tabsAll: [{id: 'opener', url: 'https://test.invalid/'}, {id: 'popup', url: 'about:blank'}],
    lastStripPages: [], frameCache: new Map(), BidiDriver: class {}, drv: null,
    stopVideo: noop, renderTabOwner: noop, renderTabStrip: noop, startSwitching: noop,
    doConnect: async () => {
      const id = context.pageId;
      if (id === 'popup') { popupStarted(); await popupReady; }
      attached.push(id);
    },
  });
  vm.runInContext(html.slice(start, end), context);
  const opening = context.switchTab('popup');
  await popupConnecting;
  const back = context.switchTab('opener');
  finishPopup();
  await Promise.all([opening, back]);
  assert.deepEqual(attached, ['popup', 'opener']);
  assert.equal(context.pageId, 'opener');
  assert.equal(context.E.urlInput.value, 'https://test.invalid/');
});

test('popup lookup prefers its opener ID and yields to manual tab switches', async () => {
  const html = readFileSync(new URL('../handoff.html', import.meta.url), 'utf8');
  const start = html.indexOf('  popup: async (owner');
  const end = html.indexOf('  // The page asks', start);
  assert.ok(start >= 0 && end > start);
  const switched = [];
  const options = {
    pageId: 'opener', target: {sessionId: 'browser'}, tabRequest: 0, activeTabRequest: 0, tabsAll: [],
    popupOpeners: new Map(), sleep: async () => {},
    fetchTargets: async () => [
      {id: 'unrelated', url: 'https://test.invalid/requested', sessionId: 'browser'},
      {id: 'popup', url: 'https://test.invalid/redirected', sessionId: 'browser'},
    ],
    switchTab: id => switched.push(id),
    drv: {cdp: {call: async () => ({targetInfos: [{targetId: 'popup', openerId: 'opener'}]})}},
  };
  const context = vm.createContext(options);
  const {popup} = vm.runInContext(`({${html.slice(start, end)}})`, context);
  await popup(context.drv, 'https://test.invalid/requested');
  assert.deepEqual(switched, ['popup']);
  assert.equal(context.popupOpeners.get('popup'), 'opener');

  const late = popup(context.drv, 'https://test.invalid/requested');
  context.tabRequest++;
  await late;
  assert.deepEqual(switched, ['popup']);
});

test('a frame decoded after a tab switch cannot replace the selected picture', async () => {
  const html = readFileSync(new URL('../handoff.html', import.meta.url), 'utf8');
  const start = html.indexOf('let frameSeq =');
  const end = html.indexOf('async function refreshInfo()', start);
  assert.ok(start >= 0 && end > start);
  let finishOld, discarded = false;
  const oldImage = new Promise(resolve => { finishOld = resolve; });
  const rendered = [];
  const context = vm.createContext({
    createImageBitmap: data => data === 'old' ? oldImage : Promise.resolve({id: data}),
    base64ToBlob: data => data,
    refitting: false, sizeCanvas: () => {}, lastBitmap: null,
    E: {view: {}}, ctx: {drawImage: img => rendered.push(img.id)},
  });
  vm.runInContext(html.slice(start, end), context);
  const oldFrame = context.drawFrame('old', {});
  vm.runInContext('drawnSeq = ++frameSeq', context);
  finishOld({id: 'old', close: () => { discarded = true; }});
  await oldFrame;
  assert.equal(discarded, true);
  assert.deepEqual(rendered, []);
  await context.drawFrame('selected', {});
  assert.deepEqual(rendered, ['selected']);
});

test('a slow device skips to the next keyframe and does not restart the stream over and over', async () => {
  const html = readFileSync(new URL('../handoff.html', import.meta.url), 'utf8');
  const start = html.indexOf('const video = {');
  const end = html.indexOf('function drawVideoFrame', start);
  assert.ok(start >= 0 && end > start);
  let now = 0;
  const sockets = [], decoded = [];
  let queue = 0;
  class VideoDecoder {
    state = 'unconfigured';
    get decodeQueueSize() { return queue; }
    configure() { this.state = 'configured'; }
    decode(chunk) { decoded.push(chunk.type); }
    close() { this.state = 'closed'; }
  }
  const drv = {evaluate: async () => [800, 600, 87, true], setVideo: async () => {}};
  const context = vm.createContext({
    performance: {now: () => now}, console, URLSearchParams, Uint8Array, VideoDecoder,
    EncodedVideoChunk: class { constructor(init) { Object.assign(this, init); } },
    WebSocket: class { constructor() { sockets.push(this); } close() {} },
    CdpDriver: class {}, VIEW_SIZE: '[]', chromeHeight: () => 87, fitLayout: false, applied: null,
    location: {protocol: 'https:', host: 'x.test'}, drv, pageId: 'p', target: {id: 'p', sessionId: 's'},
  });
  vm.runInContext(html.slice(start, end), context);
  const settle = () => new Promise(resolve => { setImmediate(resolve); });
  const send = key => sockets.at(-1).onmessage({data: new Uint8Array([key ? 1 : 0, 9]).buffer});
  await context.startVideo();
  send(true);
  send(false);
  assert.deepEqual(decoded, ['key', 'delta']);
  // Behind: this frame and the ones that build on it are skipped, also once it caught up.
  queue = 4;
  send(false);
  queue = 0;
  now += 100;
  send(false);
  assert.deepEqual(decoded, ['key', 'delta']);
  send(true);
  send(false);
  assert.deepEqual(decoded, ['key', 'delta', 'key', 'delta']);
  assert.equal(sockets.length, 1);
  // Always behind for a minute, with a keyframe only from a fresh encoder.
  for (let i = 0; i < 600; i++) {
    const before = sockets.length;
    queue = 4;
    send(false);
    now += 100;
    await settle();
    if (sockets.length > before) send(true);
  }
  assert.ok(sockets.length > 1, 'restarts for a keyframe');
  assert.ok(sockets.length <= 7, `restarts at most every 10 s, got ${sockets.length - 1} in a minute`);
});

test('the live view leaves what the AI agent caused to the agent', async () => {
  const html = readFileSync(new URL('../handoff.html', import.meta.url), 'utf8');
  const start = html.indexOf('const PERSON_WINDOW');
  const end = html.indexOf('// The page\'s conditional passkey request', start);
  assert.ok(start >= 0 && end > start);
  const box = {hidden: true, children: new Set(), get childElementCount() { return this.children.size; }, append(el) { this.children.add(el); el.parent = this; }};
  const element = () => ({append() {}, remove() { this.parent?.children.delete(this); }, setAttribute() {}});
  let state = {agent_ms_ago: null, passkey_armed: false, create_armed: false};
  const toasts = [], asked = [], answers = [];
  const context = vm.createContext({
    performance, setInterval, clearInterval, encodeURIComponent,
    sharedBrowserId: null, target: {sessionId: 's1'}, authHeaders: () => ({}),
    fetch: async () => ({ok: true, json: async () => state}),
    $: id => (id === 'agentNotes' ? box : null), document: {createElement: element},
    toast: text => toasts.push(text), showPasskeyOffer() {}, passkeyOffer: null, drv: null,
  });
  vm.runInContext(html.slice(start, end), context);
  const d = {
    lastInput: -1e9, shared: false,
    passkeyAnswer: (id, answer) => answers.push([id, answer]),
    h: {passkey: async req => { asked.push(req.id); return true; }, passkeyCreate: async req => { asked.push(req.id); return true; }},
  };
  context.drv = d;
  const now = performance.now();

  // causedBy: the person's recent input wins over an older agent action, and the other way round.
  assert.equal(context.causedBy({lastInput: now - 1000}, {agent_ms_ago: 5000}), 'person');
  assert.equal(context.causedBy({lastInput: now - 5000}, {agent_ms_ago: 1000}), 'agent');
  assert.equal(context.causedBy({lastInput: -1e9}, {agent_ms_ago: null}), null);
  assert.equal(context.causedBy({lastInput: -1e9}, {agent_ms_ago: 10 * 60000}), null);

  // Armed for the site: straight to the agent's hook.
  state = {agent_ms_ago: 500, passkey_armed: true, create_armed: false};
  await context.passkeyRequested(d, JSON.stringify({id: 'a', rpId: 'github.com'}));
  assert.deepEqual(answers.pop(), ['a', true]);
  assert.equal(asked.length, 0);

  // Caused by the agent, not armed: held with a note, released once the agent arms.
  state = {agent_ms_ago: 500, passkey_armed: false, create_armed: false};
  await context.passkeyRequested(d, JSON.stringify({id: 'b', kind: 'create', rpId: 'example.org', user: {}}));
  assert.equal(box.childElementCount, 1);
  assert.equal(answers.length, 0);
  state = {agent_ms_ago: 800, passkey_armed: false, create_armed: true};
  await new Promise(resolve => setTimeout(resolve, 1700));
  assert.deepEqual(answers.pop(), ['b', true]);
  assert.equal(box.childElementCount, 0);

  // The person's own: claimed and asked in the view.
  d.lastInput = performance.now();
  state = {agent_ms_ago: 60000, passkey_armed: false, create_armed: false};
  await context.passkeyRequested(d, JSON.stringify({id: 'c', rpId: 'example.org'}));
  assert.deepEqual(answers.shift(), ['c', 'claim']);
  assert.deepEqual(asked, ['c']);
  context.clearAgentNotes();
});

// `code` from one of the pages, with stand-ins for what it uses.
const pageCode = (file, from, to) => {
  const html = readFileSync(new URL(`../${file}`, import.meta.url), 'utf8');
  const start = html.indexOf(from), end = html.indexOf(to, start);
  assert.ok(start >= 0 && end > start, `${file}: ${from}`);
  return html.slice(start, end);
};
const cdpCalls = (h, method) => h.calls.filter(c => c[0] === 'cdp' && c[2] === method);
const relayed = (s, id) => s.sent.find(m => m.type === 'cdp_result' && m.id === id);

test('a tab list does not wait for icons, and an older run never sends after a newer one', async () => {
  const h = harness(); const s = await h.pair();
  const icons = new Map(), png = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  h.context.AbortController = AbortController;
  h.context.fetch = url => new Promise(resolve => icons.set(url, () => resolve(new Response(png))));
  h.tabs.get(1).favIconUrl = 'https://one.example/icon.png';
  await h.message({type: 'share', tabs: [1], control: false});
  const lists = () => s.sent.filter(m => m.type === 'tabs');
  assert.equal(lists().at(-1).tabs[0].title, 'Shared');
  assert.ok(!s.sent.some(m => m.type === 'favicons'));
  icons.get('https://one.example/icon.png')();
  for (let i = 0; i < 5; i++) await h.flush();
  assert.equal(s.sent.at(-1).type, 'favicons');
  assert.equal(s.sent.at(-1).favicons[0].id, 1);
  // Known by now: it follows the next list at once.
  await h.context.publish();
  assert.deepEqual(s.sent.slice(-2).map(m => m.type), ['tabs', 'favicons']);
  // The older run is still reading its tab when the newer one has sent its list.
  const get = h.api.tabs.get, before = lists().length;
  let release;
  h.api.tabs.get = id => new Promise(resolve => { release = () => resolve({...h.tabs.get(id), title: 'Old'}); });
  const older = h.context.publish(); await h.flush();
  h.api.tabs.get = async id => ({...await get(id), title: 'New'});
  await h.context.publish();
  release(); await older;
  assert.deepEqual(lists().slice(before).map(m => m.tabs[0].title), ['New']);
});

test('closing many tabs publishes once', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1, 4], control: false});
  const timers = [];
  h.context.setTimeout = fn => timers.push(fn);
  h.context.clearTimeout = id => { if (id) timers[id - 1] = null; };
  const before = s.sent.filter(m => m.type === 'tabs').length;
  for (const id of [1, 4]) { h.tabs.delete(id); h.listeners.removed(id); }
  await h.flush();
  assert.equal(s.sent.filter(m => m.type === 'tabs').length, before);
  for (const fn of timers) fn?.();
  await h.flush();
  const lists = s.sent.filter(m => m.type === 'tabs').slice(before);
  assert.deepEqual(lists.map(m => m.tabs.length), [0]);
});

test('viewers of a tab share its screencast: it ends with the last of them', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  await h.flush();
  let id = 0;
  const ask = async (channel, method, params = {}) => { s.receive({type: 'cdp', channel, tab: 1, id: ++id, method, params}); await h.flush(); return id; };
  await ask('a', 'Page.startScreencast', {format: 'jpeg', quality: 80, maxWidth: 1600, maxHeight: 500});
  await ask('b', 'Page.startScreencast', {format: 'jpeg', quality: 60, maxWidth: 400, maxHeight: 900});
  const last = cdpCalls(h, 'Page.startScreencast').at(-1)[3];
  assert.deepEqual([last.maxWidth, last.maxHeight, last.quality], [1600, 900, 80]);
  const stops = cdpCalls(h, 'Page.stopScreencast').length;
  assert.ok(relayed(s, await ask('b', 'Page.stopScreencast')).result);
  assert.equal(cdpCalls(h, 'Page.stopScreencast').length, stops);
  // The other one only disappears.
  s.receive({type: 'cdp_close', channel: 'a', tab: 1}); await h.flush();
  assert.equal(cdpCalls(h, 'Page.stopScreencast').length, stops + 1);
  // The next viewer is alone again, with its own size.
  await ask('c', 'Page.startScreencast', {format: 'jpeg', quality: 60, maxWidth: 400, maxHeight: 900});
  assert.equal(cdpCalls(h, 'Page.startScreencast').at(-1)[3].maxWidth, 400);
  assert.equal(cdpCalls(h, 'Page.stopScreencast').length, stops + 1);
});

test('a viewer that leaves before its screencast starts is not counted', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  await h.flush();
  const get = h.api.tabs.get;
  let release;
  h.api.tabs.get = id => new Promise(resolve => { release = () => resolve(get(id)); });
  s.receive({type: 'cdp', channel: 'gone', tab: 1, id: 1, method: 'Page.startScreencast', params: {}});
  await h.flush();
  s.receive({type: 'cdp_close', channel: 'gone', tab: 1});
  h.api.tabs.get = get;
  release(); await h.flush();
  assert.ok(relayed(s, 1).error);
  assert.equal(cdpCalls(h, 'Page.startScreencast').length, 0);
});

test('Firefox applies input in order, and one that hangs does not block the tab', async () => {
  const h = harness(true); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: true});
  await h.flush();
  const timers = [];
  h.context.setTimeout = (fn, ms) => { timers.push({fn, ms}); return timers.length; };
  const executeScript = h.api.scripting.executeScript;
  const actions = () => h.calls.filter(c => c[0] === 'script' && ['pointerMove', 'scroll', 'type'].includes(c[1].args?.[0])).map(c => c[1].args);
  let hang = true;
  h.api.scripting.executeScript = args => hang ? new Promise(() => {}) : executeScript(args);
  const input = (id, method, params) => s.receive({type: 'cdp', channel: 'view', tab: 1, id, method, params});
  input(1, 'Input.dispatchMouseEvent', {type: 'mouseMoved', x: 1, y: 1});
  await h.flush();
  input(2, 'Input.dispatchMouseEvent', {type: 'mouseMoved', x: 2, y: 2});
  input(3, 'Input.dispatchMouseEvent', {type: 'mouseMoved', x: 3, y: 3});
  input(4, 'Input.dispatchMouseEvent', {type: 'mouseWheel', x: 3, y: 3, deltaX: 0, deltaY: 10});
  input(5, 'Input.dispatchMouseEvent', {type: 'mouseWheel', x: 3, y: 3, deltaX: 0, deltaY: 20});
  input(6, 'Input.insertText', {text: 'hi'});
  await h.flush();
  assert.equal(actions().length, 0);
  hang = false;
  timers.find(t => t.ms === 5000).fn();
  for (let i = 0; i < 10; i++) await h.flush();
  assert.deepEqual(actions().map(a => a[0]), ['pointerMove', 'scroll', 'type']);
  assert.equal(actions()[0][1].x, 3);
  assert.equal(actions()[1][1].deltaY, 30);
  for (const id of [2, 3, 4, 5, 6]) assert.ok(relayed(s, id).result, `input ${id}`);
});

test('a command beyond the limit is answered, not dropped', async () => {
  const h = harness(); const s = await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  await h.flush();
  h.api.debugger.sendCommand = () => new Promise(() => {});
  for (let i = 0; i < 17; i++) s.receive({type: 'command', id: `c${i}`, tab: 1, action: 'screenshot', params: {}});
  await h.flush();
  const answers = s.sent.filter(m => m.type === 'result');
  assert.deepEqual(answers.map(m => m.id), ['c16']);
  assert.match(answers[0].error, /busy/);
});

test('sound and file chunks do not wait for a slow popup action', async () => {
  const h = harness(); await h.pair();
  await h.message({type: 'share', tabs: [1], control: false});
  h.api.storage.local.set = () => new Promise(() => {});
  void h.message({type: 'autoShare', enabled: true});
  const page = {id: 'test', tab: h.tabs.get(1), frameId: 0, url: 'https://one.example/'};
  assert.equal((await h.message({type: 'mediaAudio', token: 'x'}, page)).ok, false);
  assert.equal((await h.message({type: 'fileBridge', cap: 'x'}, page)).ok, false);
});

test('Chromium hooks passkeys when a view-only share gets control', async () => {
  const h = harness();
  h.context.fetch = async () => ({text: async () => '', blob: async () => ({})});
  await h.pair();
  const hooks = () => cdpCalls(h, 'Runtime.addBinding').filter(c => c[3].name === '__bdPasskey').length;
  await h.message({type: 'share', tabs: [1], control: false});
  await h.flush();
  assert.equal(hooks(), 0);
  await h.message({type: 'share', tabs: [1], control: true});
  await h.flush();
  assert.equal(hooks(), 1);
});

test('a live view fetches a shared download only when it is wanted, or needed before the tap', () => {
  const code = pageCode('handoff.html', 'function downloadEvent(d) {', '\nasync function saveDownload(');
  const run = ({recent, help}) => {
    const fetched = [], saved = [];
    const context = vm.createContext({
      downloads: {owner: {}, list: new Map(), wanted: new Set(), blobs: new Map()}, DL_WANT_WINDOW: 1,
      drv: {inputRecent: () => recent}, saveNeedsHelp: () => help, prefetchFile: async () => {},
      sharedDownloadUrl: async d => { fetched.push(d.id); }, saveDownload: async d => { saved.push(d.id); return true; },
      toast() {}, showTray() {}, renderDownloadsMenu() {},
    });
    vm.runInContext(code, context);
    for (const state of ['in_progress', 'completed']) context.downloadEvent({id: 'one', name: 'a.zip', state});
    return {fetched, saved};
  };
  assert.deepEqual(run({recent: false, help: false}), {fetched: [], saved: []});
  assert.deepEqual(run({recent: true, help: false}), {fetched: [], saved: ['one']});
  assert.deepEqual(run({recent: false, help: true}), {fetched: ['one'], saved: []});
});

test('dashboard pictures are released, and one that failed is tried again', async () => {
  let now = 1000, answer = {ok: false}, count = 0;
  const revoked = [];
  const context = vm.createContext({
    Date: {now: () => now}, AbortSignal, authHeaders: () => ({}),
    fetch: async () => { count++; return answer; },
    URL: {createObjectURL: () => `blob:${count}`, revokeObjectURL: url => revoked.push(url)},
  });
  vm.runInContext(pageCode('dashboard.html', 'const PICTURE_RETRY', "// A profile's own picture"), context);
  const cache = new Map(), flush = () => new Promise(resolve => setImmediate(resolve));
  const get = key => context.blobPicture(cache, key, '/x', () => {});
  assert.equal(get('a'), ''); await flush();
  assert.equal(get('a'), ''); assert.equal(count, 1);
  now += 60001; answer = {ok: true, blob: async () => ({})};
  get('a'); await flush();
  assert.equal(get('a'), 'blob:2');
  get('b');   // dropped while it loads
  context.dropPictures(cache, new Set());
  await flush();
  assert.deepEqual(revoked, ['blob:2']);
  assert.equal(cache.size, 0);
});

test('the dashboard draws the visible section only, and refreshes pictures one round at a time', async () => {
  const drawn = [], names = ['Sessions', 'Profiles', 'Recordings', 'Nodes', 'Engines', 'Labels', 'ViewActions'];
  const asked = [];
  const context = vm.createContext({
    ...Object.fromEntries(names.map(name => [`render${name}`, () => drawn.push(name)])),
    view: 'profiles', ov: {}, innerHeight: 100, CSS: {escape: v => v}, URL, shots: new Map(), byKey: {sessions: new Map()},
    keyOf: {session: s => s}, dashboardSessions: () => ['a', 'b', 'c', 'd', 'e'],
    document: {hidden: false, querySelector: () => ({getBoundingClientRect: () => ({top: 0, bottom: 10})})},
  });
  vm.runInContext(pageCode('dashboard.html', 'function renderView() {', '\n// The node filter lives'), context);
  vm.runInContext(pageCode('dashboard.html', 'const SHOTS_AT_ONCE', "\n// One card's picture"), context);
  context.refreshShot = s => new Promise(resolve => asked.push({s, resolve}));
  context.renderView();
  assert.deepEqual(drawn, ['Profiles', 'ViewActions']);
  await context.refreshShots();
  assert.equal(asked.length, 0);
  context.view = 'sessions';
  const round = context.refreshShots();
  await context.refreshShots();
  assert.deepEqual(asked.map(a => a.s), ['a', 'b', 'c']);
  // One that hangs does not hold up the others.
  for (let i = 1; i < 5; i++) { asked[i].resolve(false); await new Promise(resolve => setImmediate(resolve)); }
  assert.equal(asked.length, 5);
  asked[0].resolve(true); await round;
  assert.equal(drawn.at(-1), 'Sessions');
});

test('agents look as the node says, variants like their agent, and plain when switched off', () => {
  const common = readFileSync(new URL('../assets/common.js', import.meta.url), 'utf8');
  const start = common.indexOf('const AGENT_SVG = {');
  const end = common.indexOf('// Markdown for notes', start);
  assert.ok(start >= 0 && end > start);
  const context = vm.createContext({});
  vm.runInContext(common.slice(start, end), context);
  const look = (name) => {
    context.c = {agent_name: name, from: 'node'};
    return Array.from(vm.runInContext('[agentBrand(c), agentShort(c), agentStyle(c)]', context));
  };
  // Before the node has answered
  assert.deepEqual(look('claude-code 2.1.3'), ['claude', 'claude', '']);
  context.setAgentLooks([
    {id: 'claude', kind: 'claude', label: 'Claude', icon: '', color: '#d97757'},
    {id: 'agy', kind: 'agy', label: 'Antigravity', icon: '', color: null},
    {id: 'claude-team', kind: 'claude', label: 'Claude Team', icon: '', color: '#af87ff'},
    {id: 'evil', kind: 'constructor', label: '<b>', icon: '', color: '"><script>'},
  ]);
  const team = ['claude', 'Claude Team', ' style="--agent:#af87ff"'];
  assert.deepEqual(look('claude-team 2.1.3'), team);
  assert.deepEqual(look('claude-code 2.1.3 (team)'), team);
  assert.deepEqual(look('claude-lab 2.1.3'), ['claude', 'claude-lab', ' style="--agent:#d97757"']);
  assert.deepEqual(look('antigravity'), ['antigravity', 'Antigravity', '']);
  assert.deepEqual(look('evil'), ['agent', '<b>', '']);
  assert.deepEqual(look('something 1'), ['agent', 'something', '']);
  context.setAgentLooks([]);
  assert.deepEqual(look('claude-team 2.1.3'), ['agent', 'claude-team', '']);
});
