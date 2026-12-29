// The page's side of saving it as one HTML file (see page_save.rs), evaluated in an
// isolated world (Firefox: a sandbox) after SingleFile's script: the page neither sees
// nor influences it. SingleFile asks for the page's files here; the
// daemon takes the addresses (`next`), has the browser load them, which works for
// other sites' files too, and hands them in (`part`, `end`).
(privateFields, scroll, firefox) => {
  // Where the page enforces Trusted Types, HTML needs a policy, here too. The page
  // does not get this one, nor what is changed for it.
  const parse = (html) => new DOMParser().parseFromString(html, 'text/html');
  try { parse(''); } catch {
    let policy;
    try {
      policy = trustedTypes.createPolicy('bd-save', { createHTML: (html) => html, createScript: (text) => text });
    } catch {
      throw new Error('its security policy (Trusted Types) does not let SingleFile work');
    }
    // On the prototypes: SingleFile holds on to the classes.
    const { parseFromString } = DOMParser.prototype;
    DOMParser.prototype.parseFromString = function (html, type) {
      return parseFromString.call(this, policy.createHTML(html), type);
    };
    const wrap = (proto, name, trusted) => {
      const { get, set, ...rest } = Object.getOwnPropertyDescriptor(proto, name) || {};
      if (set) Object.defineProperty(proto, name, { ...rest, get, set(value) { set.call(this, trusted(value, this)); } });
    };
    const script = (text, node) => (node instanceof HTMLScriptElement ? policy.createScript(text ?? '') : text);
    wrap(Element.prototype, 'innerHTML', (html) => policy.createHTML(html));
    wrap(ShadowRoot.prototype, 'innerHTML', (html) => policy.createHTML(html));
    wrap(Node.prototype, 'textContent', script);
    for (const name of ['textContent', 'innerText', 'text']) wrap(HTMLScriptElement.prototype, name, script);
  }
  const waiting = new Map(), state = {};
  // By address: SingleFile asks for some more than once.
  const files = new Set(), failed = new Set();
  let queue = [], wake = null, last = 0;
  const poke = () => { if (wake) { wake(); wake = null; } };
  const load = async (url) => {
    url = String(url);
    if (/^(blob|data):/i.test(url)) return fetch(url);
    if (firefox) {
      // What the page may read itself does not need the daemon.
      try {
        const res = await fetch(url, { cache: 'force-cache' });
        const body = await res.arrayBuffer();
        (res.ok ? files : failed).add(url);
        return { status: res.status, headers: res.headers, arrayBuffer: async () => body };
      } catch { /* another site's, or the page's policy */ }
    }
    return new Promise((resolve) => {
      waiting.set(++last, { url, resolve, parts: [] });
      queue.push({ id: last, url });
      poke();
    });
  };
  // Card and one-time-code fields lose their value (SingleFile leaves passwords
  // out itself), also in shadow roots, which are templates here.
  const inert = document.implementation.createHTMLDocument('');
  const strip = (html) => html.replace(/<input\b(?:[^>"']|"[^"]*"|'[^']*')*>/gi, (tag) => {
    const box = inert.createElement('div');
    box.innerHTML = tag;
    const field = box.firstElementChild;
    if (!field || !field.hasAttribute('value') || !field.matches(privateFields)) return tag;
    field.removeAttribute('value');
    return box.innerHTML;
  });
  // Lazy images load when they come near the viewport.
  const showAll = async () => {
    const wait = (ms) => new Promise((done) => setTimeout(done, ms));
    const [x, y, end] = [scrollX, scrollY, Date.now() + 15000];
    const to = (left, top) => scrollTo({ left, top, behavior: 'instant' });
    for (let at = 0; at < document.documentElement.scrollHeight && Date.now() < end; at += innerHeight * 0.8) {
      to(x, at);
      await wait(120);
    }
    const loading = () => [...document.images].some((i) => !i.complete && i.loading !== 'lazy');
    while (loading() && Date.now() < end) await wait(200);
    to(x, y);
    await wait(200);
  };
  const save = async () => {
    if (scroll) await showAll();
    const io = { fetch: load, frameFetch: load };
    singlefile.init(io);
    const data = await singlefile.getPageData({
      url: location.href,
      // Their images, that is: hidden text stays.
      removeHiddenElements: true,
      removeUnusedStyles: true,
      removeUnusedFonts: true,
      removeAlternativeFonts: true,
      removeAlternativeMedias: true,
      removeAlternativeImages: true,
      groupDuplicateImages: true,
      removeFrames: true,
      blockScripts: true,
      blockVideos: true,
      blockAudios: true,
      compressHTML: true,
      insertSingleFileComment: true,
      insertCanonicalLink: true,
      insertMetaCSP: true,
      loadDeferredImages: false,
    }, io, document, window);
    state.html = strip(data.content);
    state.title = data.title || document.title;
  };
  globalThis.bdSave = {
    // The files to load since the last call, or the end.
    async next() {
      if (!queue.length && !state.done) await new Promise((r) => { wake = r; });
      const load = queue;
      queue = [];
      if (!state.done || load.length) return { load };
      return { load, done: true, error: state.error, title: state.title, url: location.href, day: new Date().toISOString().slice(0, 10), files: files.size, failed: failed.size };
    },
    part(id, data, base64) {
      waiting.get(id).parts.push(base64 ? Uint8Array.from(atob(data), (c) => c.charCodeAt(0)) : new TextEncoder().encode(data));
    },
    end(id, status, headers) {
      const { url, resolve, parts } = waiting.get(id);
      waiting.delete(id);
      (status ? files : failed).add(url);
      const lower = Object.fromEntries(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), v]));
      resolve({
        status: status || 502,
        headers: { get: (name) => lower[name.toLowerCase()] ?? null },
        arrayBuffer: async () => {
          const all = new Uint8Array(parts.reduce((size, part) => size + part.length, 0));
          parts.reduce((at, part) => (all.set(part, at), at + part.length), 0);
          return all.buffer;
        },
      });
    },
    // Firefox: has the page load a file it may not read; the daemon reads the answer.
    // A policy can allow a file as an image, a font or a style only.
    async request(url, how) {
      const settled = (el) => new Promise((done) => { el.onload = el.onerror = () => done(); });
      try {
        if (how === 'fetch') await fetch(url, { mode: 'no-cors', credentials: 'include', cache: 'no-store' });
        if (how === 'image') {
          const image = new Image();
          const done = settled(image);
          // An image the page shows is not requested again, unless the address differs.
          image.src = `${url.split('#')[0]}#bd-${++last}`;
          await done;
        }
        if (how === 'font') await new FontFace('bd-save', `url(${JSON.stringify(url)})`).load();
        if (how === 'style') {
          const link = document.createElement('link');
          Object.assign(link, { rel: 'preload', as: 'style', href: url });
          const done = settled(link);
          document.documentElement.append(link);
          await Promise.race([done, new Promise((late) => setTimeout(late, 5000))]);
          link.remove();
        }
      } catch { /* the daemon sees whether anything came */ }
    },
    // The page from character `at` on, in pieces a DevTools message can carry.
    html(at) {
      let end = at + 2 * 1024 * 1024;
      if (/[\uD800-\uDBFF]/.test(state.html[end - 1] || '')) end--;
      return { text: state.html.slice(at, end), next: end < state.html.length ? end : null };
    },
  };
  save().catch((e) => { state.error = String((e && e.message) || e); }).finally(() => { state.done = true; poke(); });
}
