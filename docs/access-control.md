# Access control

Every route needs the cluster secret or a token derived from it, WebSocket upgrades included; without a cluster secret the daemon stays open, but the checks on `Host` and `Origin` below still apply.

- **Routes without sign-in:** the static assets, `/health`, `/json/version`, `POST /api/agent-topic`, `/` and `/handoff/`, which hand out the cookie (with [OIDC sign-in](#openid-connect-sign-in) they first send a browser without a sign-in to the provider), the sign-in routes `/auth/oidc/*`, and public links (`/share/<node>/<token>[/<what>]`, checked by their token).
- **Cookie `bd_auth`:** an HMAC-SHA256 token (valid 30 days; `HttpOnly`, `SameSite=Strict`, `Secure` behind `X-Forwarded-Proto: https`) derived from the cluster secret, so it survives restarts and works on every node of the mesh. The pages never contain the secret.
- **Other ways in:** `Authorization: Bearer <token>`, `?auth=<token>` (CDP endpoints for tools that cannot set a header, e.g. `wss://node/chromium?auth=...`; `browser-daemon mcp` does this itself), and the cluster secret itself as a bearer or `X-Browser-Cluster-Secret` (peers, the CLI, the secret agent). `GET /api/auth/token` returns `{"token", "expires_at"}`. The secret is compared in constant time and never goes into a URL.
- **Secret only:** the secret agent routes (`/api/secret-agent/*`), `POST /api/pages/{id}/autofill`, [runs](run.md) (`POST /api/run`, also through a peer), `POST /api/sessions/{id}/login`, and adding or removing peers refuse a token, because a page running in a session can obtain one (peers receive the cluster secret).
- **`Host` and `Origin`:** the `Host` must be the public URL's host, `127.0.0.1`, `localhost` or `[::1]` on the bind port, or one given with `--allowed-host HOST[:PORT]` (repeatable); anything else is 403 (DNS rebinding). An `Origin` header must be the node itself, so another site cannot open a WebSocket. Requests a browser marks `Sec-Fetch-Site: cross-site` or `same-site` are refused, except a click through to `/` or `/handoff/`.
- **Browsers cannot reach the daemon:** a session's relay refuses loopback and link-local addresses, the daemon's ports on this machine's other addresses, and the host names of the mesh's daemons (this node's, its peers'), and Chromium and Firefox send loopback through the relay too. A page or an agent therefore cannot open `http://127.0.0.1:3001/` in its own browser to get a cookie.
- **Service worker:** caches icons and the manifest only, never pages or API answers.

## OpenID Connect sign-in

By default the pages that hand out the `bd_auth` cookie, `/` and `/handoff/`, are open to anyone who can reach the node, and a reverse proxy with a login (oauth2-proxy and the like) in front keeps strangers out. With OIDC configured the daemon does that itself: a browser without a valid cookie (or token) is sent to the provider, and gets the cookie only after a verified sign-in. Without it nothing changes, so a gate in front keeps working. Every other route (`/api/...`, CDP, peers, `/api/extension/config` and `/connect`) is checked as before, by the cluster secret or a token.

It is the authorization code flow with PKCE (S256), `state` and `nonce`, for a confidential client. The ID token is verified against the provider's keys (ES256 and RS256 and the like, by `openidconnect`): signature, `iss`, `aud`, `exp` and `nonce`. Nothing a client sends can steer the login: the nonce, PKCE verifier, return path and redirect URI stay in the daemon's memory under the random `state` (10 minutes, one use), tied to the browser by a short-lived `bd_oidc` cookie. The return path must be a relative path of this site.

| Option (`services.browser-daemon.oidc.`) | Flag | Environment |
| --- | --- | --- |
| `enable` | (all three flags below given) | |
| `issuerUrl` | `--oidc-issuer-url` | `BROWSER_DAEMON_OIDC_ISSUER_URL` |
| `clientId` | `--oidc-client-id` | `BROWSER_DAEMON_OIDC_CLIENT_ID` |
| `clientSecretFile` | `--oidc-client-secret-file` | `BROWSER_DAEMON_OIDC_CLIENT_SECRET_FILE` |
| `allowedGroups` | `--oidc-allowed-group` (repeat) | `BROWSER_DAEMON_OIDC_ALLOWED_GROUPS` (comma-separated) |

The issuer must be https (http only on loopback) and needs a cluster secret on the node, which signs the cookie; the daemon refuses to start otherwise. The client secret is read from a file; the NixOS module hands it over with `LoadCredential`, so the service user need not read it. The provider is contacted lazily (discovery and keys are cached for 10 minutes and looked up again when a token does not verify), so a provider that is down at startup does not keep the daemon from starting; sign-in then answers 502.

**Groups.** With `allowedGroups` the daemon asks for the `groups_name` scope and requires one of them in the ID token's `groups` claim. A short name (`admins`) and the SPN of the same group (`admins@id.example.com`) are the same group, in the configuration and in the claim; two SPNs must be equal. Without `allowedGroups` any user the provider signs in may use the daemon, so restrict who may use the client at the provider.

**Routes.** `GET /auth/oidc/login[?return=/path]` starts a login; `GET /auth/oidc/callback` is where the provider sends the browser back (it answers with a page that continues to the original page by navigation, because a redirect chain that started on the provider's site would not carry the `SameSite=Strict` cookie); `GET /auth/oidc/logout` clears the `bd_auth` cookie and, when the provider advertises an `end_session_endpoint`, continues there. The cookie is a stateless token: signing out removes it from that browser only, and it is valid until it expires (30 days) wherever a copy exists.

**Redirect URIs.** The redirect URI is built from the `Host` the request came in on, but only a `Host` the node answers to (the public URL's host, `--allowed-host` values, loopback; anything else is 403), never an unvalidated header. The scheme is `https` when the proxy sends `X-Forwarded-Proto: https`, the public URL's scheme for the public host, and `http` otherwise. Register at the provider one URI per name the browsers use:

- `<publicUrl>/auth/oidc/callback`, for example `https://browser.example.org/auth/oidc/callback`;
- the same for every `allowedHosts` name browsers use, with the scheme and port they use, for example `https://browser-13.example.org/auth/oidc/callback`;
- for local use `http://localhost:3001/auth/oidc/callback` (loopback names are accepted on the bind port).

A host without its URI registered fails at the provider with a redirect URI mismatch. **Behind a reverse proxy that rewrites `Host`.** When the public proxy forwards to the node under the node's own (mesh) name, the browser's name arrives in `X-Forwarded-Host`. The daemon uses the first value of that header for the redirect URI when the node answers to it (the public URL's host or an `allowedHosts` entry, so add the public names there), and otherwise ignores it and uses `Host`: a forwarded host the node does not know is never trusted. The scheme follows `X-Forwarded-Proto` as above. Login, callback and logout compute the redirect URI the same way from the same headers, so the callback matches what login sent. Have the proxy send both `X-Forwarded-Host` (the name the browser used) and `X-Forwarded-Proto`, and register the redirect URIs of the public names, not the mesh names.

### Kanidm example

```bash
kanidm system oauth2 create browser-daemon "Browser Daemon" https://browser.example.org
kanidm system oauth2 enable-localhost-redirects browser-daemon   # only for http://localhost
kanidm system oauth2 add-redirect-url browser-daemon https://browser.example.org/auth/oidc/callback
kanidm system oauth2 add-redirect-url browser-daemon https://browser-13.example.org/auth/oidc/callback
kanidm system oauth2 update-scope-map browser-daemon browser-daemon-users openid profile email groups_name
kanidm system oauth2 show-basic-secret browser-daemon            # the client secret: into a secret file
```

```nix
services.browser-daemon = {
  publicUrl = "https://browser.example.org";
  allowedHosts = [ "browser-13.example.org" ];
  clusterSecretFile = "/run/secrets/browser-daemon/cluster-secret";
  oidc = {
    enable = true;
    issuerUrl = "https://id.example.com/oauth2/openid/browser-daemon";
    clientId = "browser-daemon";
    clientSecretFile = "/run/secrets/browser-daemon/oidc-client-secret";
    allowedGroups = [ "browser-daemon-users" ];
  };
};
```

Kanidm signs ID tokens with ES256 by default and serves one issuer per client (`/oauth2/openid/<client>`). Kanidm's access control is deny by default: a user needs a scope map (above) to sign in. Once it works, remove the SSO gate from the reverse proxy for `/` and `/handoff/`; keep `/share/` as it is.
