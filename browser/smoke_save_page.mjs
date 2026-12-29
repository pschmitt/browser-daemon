// Saving a page as one HTML file (POST /api/pages/{id}/save): the page's files and
// another site's (no CORS) are inside, late images too, field values that are private
// are not. With PLAYWRIGHT_DIR (playwright-core, see smoke_playwright.mjs) also the
// live view's Save page; with FIREFOX all of it in Firefox too; SHOTS is a directory for pictures of its menu. Real daemon
// and Chromium, per-session Xvfb; the page is served as in smoke_auth_export.mjs.
// Needs openssl and SingleFile's script (SINGLE_FILE). Node 22+.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {chmod, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {createServer as httpsServer} from 'node:https';
import {createServer as tcpServer} from 'node:net';
import {networkInterfaces, tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {createRequire} from 'node:module';

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
async function until(fn) {
  const deadline = Date.now() + 60000;
  while (Date.now() < deadline) { try { const value = await fn(); if (value) return value; } catch {} await sleep(250); }
  throw new Error('Page save check timed out');
}
async function freePort() {
  const s = tcpServer(); await new Promise(resolve => s.listen(0, '127.0.0.1', resolve));
  const port = s.address().port; await new Promise(resolve => s.close(resolve)); return port;
}

const directory = await mkdtemp(join(tmpdir(), 'browser-save-page-'));
const children = [], servers = [];
try {
  const daemonPort = await freePort();
  const secret = randomBytes(32).toString('hex');
  const secretFile = join(directory, 'test-secret');
  await writeFile(secretFile, secret, {mode: 0o600});
  const base = `http://127.0.0.1:${daemonPort}`;
  const headers = {'X-Browser-Cluster-Secret': secret, 'Content-Type': 'application/json'};
  const lan = process.env.SMOKE_HOST || Object.values(networkInterfaces()).flat().find(i => i.family === 'IPv4' && !i.internal)?.address;
  if (!lan) throw new Error('No LAN address (set SMOKE_HOST)');
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes', '-days', '1', '-subj', '/CN=smoke', '-keyout', join(directory, 'key.pem'), '-out', join(directory, 'cert.pem')], {stdio: 'ignore'});
  const wrap = async (name, program, flags) => {
    const path = join(directory, name);
    await writeFile(path, `#!/bin/sh\nexec ${JSON.stringify(program)} ${flags} "$@"\n`);
    await chmod(path, 0o755);
    return path;
  };
  const chromium = await wrap('chromium', process.env.CHROMIUM || 'chromium', '--ignore-certificate-errors');
  const args = ['run', '--bind', `127.0.0.1:${daemonPort}`, '--public-url', base, '--profile-dir', join(directory, 'profiles'), '--recordings-dir', join(directory, 'recordings'), '--cluster-secret-file', secretFile, '--record-sessions', 'false', '--display-mode', 'per-session', '--chromium', chromium, '--xvfb', process.env.XVFB || 'Xvfb'];
  if (process.env.FIREFOX) args.push('--firefox', process.env.FIREFOX);
  // Without it: the one the binary was built with.
  if (process.env.SINGLE_FILE) args.push('--single-file', process.env.SINGLE_FILE);
  children.push(spawn(resolve('target/debug/browser-daemon'), args, {stdio: process.env.SMOKE_DEBUG ? 'inherit' : 'ignore'}));
  await until(async () => (await fetch(`${base}/health`)).ok);

  const tls = {key: await readFile(join(directory, 'key.pem')), cert: await readFile(join(directory, 'cert.pem'))};
  const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64');
  const asked = [];
  const serve = async (answer) => {
    const server = httpsServer(tls, (req, res) => { asked.push(req.url); answer(req, res); });
    await new Promise(r => server.listen(0, lan, r));
    servers.push(server);
    return `https://${lan}:${server.address().port}`;
  };
  const other = await serve((req, res) => {
    if (req.url === '/moved.png') return res.writeHead(302, {Location: '/target.png'}).end();
    if (req.url === '/gone.png') return res.writeHead(404).end();
    res.writeHead(200, {'Content-Type': 'image/png'}).end(png);
  });
  const site = await serve((req, res) => {
    // Its policy lets the page show the image, and nothing fetch it.
    if (req.url === '/strict') {
      res.writeHead(200, {'Content-Type': 'text/html; charset=utf-8', 'Content-Security-Policy': `default-src 'none'; img-src ${other}`});
      return res.end(`<!doctype html><title>Strict</title><img src="${other}/strict.png"><p>Strict page`);
    }
    // Trusted Types: a policy of ours is allowed, or the error says why not.
    if (req.url.startsWith('/trusted')) {
      res.writeHead(200, {'Content-Type': 'text/html; charset=utf-8', 'Content-Security-Policy': `require-trusted-types-for 'script'${req.url === '/trusted-names' ? '; trusted-types theirs' : ''}`});
      return res.end('<!doctype html><title>Trusted</title><script>window.x = 1</script><p>Trusted page<div><template shadowrootmode=open><p>Trusted shadow<input autocomplete=one-time-code value=typed-code-1></template></div>');
    }
    if (req.url === '/style.css') return res.writeHead(200, {'Content-Type': 'text/css'}).end(`h1 { color: rgb(1, 2, 3); background: url(${other}/background.png) }`);
    res.writeHead(200, {'Content-Type': 'text/html; charset=utf-8', 'Content-Security-Policy': "script-src 'unsafe-inline'"});
    res.end(`<!doctype html><title>Desk: the "E1" / 120 kg</title><link rel=stylesheet href=/style.css><h1>Desk \u{1F6CB}</h1>
      <img src="${other}/photo.png"><img src="${other}/moved.png"><img src="${other}/gone.png">
      <input type=password id=pw><input id=card autocomplete=cc-number><input id=code autocomplete=one-time-code><input id=note><div id=host></div>
      <div style="height:6000px"></div><img loading=lazy src="${other}/late.png">
      <script>
        const root = document.getElementById('host').attachShadow({mode: 'open'});
        root.innerHTML = '<p>In the shadow</p><input id=code autocomplete=one-time-code>';
        root.getElementById('code').value = 'shadow-code-1';
        pw.value = 'typed-password-1'; card.value = '4111111111111111'; code.value = 'typed-code-1'; note.value = 'typed-note-1';
      </script>`);
  });
  const pageURL = `${site}/`;
  for (const engine of process.env.FIREFOX ? ['chromium', 'firefox'] : ['chromium']) {
  asked.length = 0;
  const launched = await (await fetch(`${base}/api/sessions`, {method: 'POST', headers, body: JSON.stringify({engine})})).json();
  const sid = launched.session_id || launched.id;
  const open = async (url) => {
    const res = await fetch(`${base}/json/new?url=${encodeURIComponent(url)}&session_id=${sid}`, {method: 'PUT', headers});
    const created = await res.json();
    assert.ok(created.id, JSON.stringify(created));
    const page = await until(async () => (await (await fetch(`${base}/json/list`, {headers})).json()).find(t => t.id === created.id && t.url === url && t.sessionId));
    await sleep(1500);
    return page;
  };
  const saveOf = (page) => (body, h = headers) => fetch(`${base}/api/pages/${encodeURIComponent(page.id)}/save`, {method: 'POST', headers: h, body: JSON.stringify({session_id: page.sessionId, ...body})});
  const page = await open(pageURL);
  const save = saveOf(page);

  const res = await save({});
  const saved = await res.json();
  assert.equal(res.status, 200, JSON.stringify(saved).slice(0, 500));
  assert.match(saved.name, /^desk-the-e1-120-kg-\d{4}-\d\d-\d\d\.html$/);
  assert.equal(saved.url, pageURL);
  assert.equal(saved.failed, 1, 'only gone.png');
  const {html} = saved;
  assert.match(html, /rgb\(1, ?2, ?3\)|#010203/, 'style');
  assert.ok(html.includes('Desk \u{1F6CB}'), 'text');
  assert.ok(html.includes('In the shadow'), 'shadow root');
  assert.ok(html.includes('data:image/png'), "another site's image");
  assert.ok(asked.includes('/late.png'), 'late image');
  assert.ok(!html.includes('attachShadow') && !/<script[^>]*>[^<]/i.test(html), 'scripts are empty');
  assert.ok(!html.includes(`src="${other}`) && !html.includes(`src=${other}`), 'nothing left to load');
  for (const value of ['typed-password-1', '4111111111111111', 'typed-code-1', 'shadow-code-1']) assert.ok(!html.includes(value), value);
  assert.ok(html.includes('typed-note-1'), 'other fields are kept');
  // The page itself is as it was, and can be saved again.
  assert.equal((await save({scroll: false})).status, 200);
  assert.equal((await save({}, {'Content-Type': 'application/json'})).status, 401);
  assert.equal((await fetch(`${base}/api/pages/nope/save`, {method: 'POST', headers, body: '{}'})).status, 404);
  assert.equal(html.match(/<img[^>]*data:image\/png/g)?.length, 3, 'photo, moved and late image');
  console.log(`${engine}: saved ${saved.files} files, ${html.length} characters`);
  const strict = await (await saveOf(await open(`${site}/strict`))({})).json();
  assert.equal(strict.failed, 0, JSON.stringify(strict).slice(0, 300));
  assert.match(strict.html, /<img[^>]*data:image\/png/, 'image under a strict policy');
  const trusted = await (await saveOf(await open(`${site}/trusted`))({})).json();
  assert.ok(trusted.html?.includes('Trusted shadow') && !trusted.html.includes('typed-code-1'), JSON.stringify(trusted).slice(0, 300));
  assert.match((await (await saveOf(await open(`${site}/trusted-names`))({})).json()).error, /Trusted Types/);
  console.log(`${engine}: strict policy and Trusted Types: ok`);

  if (process.env.PLAYWRIGHT_DIR) {
    const {chromium: playwright} = createRequire(join(resolve(process.env.PLAYWRIGHT_DIR), 'noop.js'))('playwright-core');
    const viewer = await playwright.launch({executablePath: process.env.CHROMIUM || 'chromium', args: ['--no-sandbox']});
    for (const [name, viewport] of [['wide', {width: 1280, height: 800}], ['phone', {width: 390, height: 844}]]) {
      const view = await viewer.newPage({viewport, extraHTTPHeaders: {'X-Browser-Cluster-Secret': secret}, acceptDownloads: true});
      await view.goto(`${base}/handoff/?page=${encodeURIComponent(page.id)}&session=${page.sessionId}`);
      await view.locator('#sessBtn').click();
      const item = view.locator('#smSavePage');
      await item.waitFor();
      await sleep(500);
      if (process.env.SHOTS) await view.screenshot({path: join(process.env.SHOTS, `menu-${engine}-${name}.png`)});
      const [download] = await Promise.all([view.waitForEvent('download', {timeout: 60000}), item.click()]);
      assert.equal(download.suggestedFilename(), saved.name, name);
      assert.ok((await readFile(await download.path(), 'utf8')).includes('In the shadow'), name);
      assert.equal(await item.isDisabled(), false, name);
      await view.close();
      console.log(`live view (${engine}, ${name}): ok`);
    }
    await viewer.close();
  }
  }
  console.log('page save smoke test passed');
} finally {
  for (const server of servers) { server.closeAllConnections(); server.close(); }
  for (const child of children) child.kill('SIGTERM');
  await sleep(500);
  // Chromium can still be flushing its profile right after it exits.
  await rm(directory, {recursive: true, force: true, maxRetries: 10, retryDelay: 200});
}
