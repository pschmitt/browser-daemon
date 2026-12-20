# Related work and ideas

Projects that solve neighbouring problems, what they offer and what
browser-daemon could take from them. Nothing here is implemented; each idea
is a candidate, not a plan.

## Trawl

[germondai/trawl](https://github.com/germondai/trawl) (TypeScript on Bun,
AGPL-3.0) is a self-hosted scraping service for applications and AI agents.
It fetches pages over HTTP first, reuses a challenge clearance it has already
earned, and only opens a browser (Camoufox) when it has to.

What it offers:

- **Challenge handling**: Cloudflare, Anubis, Akamai, Imperva, DDoS-Guard and
  some AWS WAF and DataDome flows, plus local solvers for Turnstile,
  reCAPTCHA v2, hCaptcha, GeeTest Slide, ALTCHA, Friendly Captcha and others.
  An optional 2Captcha fallback covers the rest.
- **Clearance reuse**: cookies from a solved challenge are cached (Redis or
  in memory) and reused for later plain HTTP requests, so a repeat request
  takes milliseconds instead of a browser solve.
- **APIs**: `/scrape`, a FlareSolverr-compatible `/v1` endpoint (the one
  Prowlarr and Jackett speak), a challenge-aware HTTP/HTTPS forward proxy, a
  TypeScript SDK, a CLI and an MCP server (Markdown, HTML, structured JSON,
  screenshots).
- **Browser sessions** that keep cookies, storage and identity between
  requests, and a dashboard with request history and failure causes.

How it relates: Trawl is a scraper that sometimes needs a browser;
browser-daemon is a browser that agents and people share. The overlap is
`browser_fetch` and the MCP reading tools. Trawl is a separate stack, and its
AGPL code cannot be copied into browser-daemon (GPL-3.0) without care, so it
is a service to run beside browser-daemon, not to merge.

## Camoucat

[daijro/camoucat](https://github.com/daijro/camoucat) (formerly Camoufox,
MPL-2.0) is a patched Firefox built for scraping and AI agents.

What it offers:

- **Fingerprint spoofing in C++**: navigator, HTTP headers, screen, WebGL,
  WebGPU, audio, fonts, speech voices, media devices, timezone, locale,
  geolocation and WebRTC IP report a device drawn from
  [BrowserForge](https://github.com/daijro/browserforge), a model of real
  visitors. Values are native, so `toString()` and property descriptors show
  no override, and workers and iframes agree with the main page.
- **Hidden automation**: Playwright talks to its Juggler protocol, which runs
  in an isolated world the page cannot see; `navigator.webdriver` is `false`
  and input arrives as trusted native events.
- **Per-context identities**: one browser can carry several identities, each
  with its own proxy.
- **Firefox's Remote Agent stays in**: `--remote-debugging-port` serves
  WebDriver BiDi, the protocol browser-daemon already uses for Firefox
  ([automation](automation.md)).
- **Prebuilt releases** for Linux x86_64 and arm64 (and macOS, Windows), with
  uBlock Origin bundled. Releases are Firefox beta builds.

How it relates: the binary could stand in for Firefox (`firefox_bin`), but
most of the stealth comes from its Python launcher, which draws the identity
and passes it in the `CAMOU_CONFIG` environment variable. An identity drawn
per launch also changes the device a site sees, which logs saved profiles out.

## Ideas

### Camoucat as an opt-in engine

A third engine next to Chromium and Firefox, packaged from the release zip,
for ephemeral and scraping sessions only.

- Generate `CAMOU_CONFIG` (call BrowserForge, or port the generator) and pin
  it per profile, so a saved profile keeps one device.
- Match timezone, locale and WebRTC IP to the session's proxy exit
  ([upstream proxies](profiles.md#upstream-proxies)).
- Check over BiDi, not Juggler: whether `navigator.webdriver` stays `false`,
  and whether the node extension, the passkey shim and autofill still work
  (Camoucat runs add-ons in private mode and stops them opening tabs).

### Optional CAPTCHA and challenge solving

Today the [MCP server](mcp.md#bot-walls) detects bot walls, waits
`--challenge-wait` seconds for them to clear and otherwise hands them to a
person with `browser_ask_human`. A solver chain could run between the wait and
the hand-off, off by default and limited to named sites:

1. **Click**: tick the Turnstile or Cloudflare checkbox with human-like input.
   The browser runs headful on a virtual display, so this often passes. Free
   and local.
2. **Token service**: 2Captcha, CapSolver and Anti-Captcha share one
   `createTask`/`getTaskResult` API. Read the site key, get a token, put it in
   the response field and call the widget's callback. Covers reCAPTCHA v2/v3,
   hCaptcha and Turnstile, not DataDome, PerimeterX or Akamai. Paid, and the
   service sees the page URL.
3. **FlareSolverr-compatible service** (FlareSolverr, Byparr, Trawl's `/v1`):
   for full-page Cloudflare walls. It returns cookies and its own user agent,
   and `cf_clearance` is bound to the IP and user agent that earned it, so the
   service must use the session's proxy and the browser must take its user
   agent. The weakest fit for a browser session, a better one for
   `browser_fetch`.

An explicit tool would cover CAPTCHAs embedded in a form, which the wall check
leaves alone on purpose. Anything unsolved still goes to `browser_ask_human`.

### Clearance reuse for `browser_fetch`

Like Trawl, keep the cookies of a cleared challenge per site and egress, and
try plain HTTP with them before driving a page.

### A FlareSolverr-compatible endpoint

Serve `/v1` (`request.get`, `request.post`, `sessions.*`) from a node, so
Prowlarr, Jackett and other FlareSolverr clients can use the mesh's browsers
and their proxies.

### Markdown and structured extraction

An MCP tool that returns a page as Markdown or as JSON for a given schema,
cheaper for an agent than a snapshot.
