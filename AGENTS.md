# Agent notes

## Project and validation

Browser Daemon is a Rust browser automation daemon with a browser extension,
Python client, Home Assistant integration, and Home Assistant app (multi-arch
Nix container image). Keep their versions and shared assets aligned with the
release instructions below.

- Run `just check` for Rust checks and formatting, `just test` for Rust tests,
  and `just browser-check` for extension checks.
- Run `python3 -m unittest discover -s container -v` for Home Assistant app
  launcher changes, and `ci/verify-container.sh` against `.#docker` for
  container image changes.
- Use the narrowest relevant checks for changes in Python, Nix, or the
  Home Assistant integration; follow that component's README and CI workflow.
- After any change of a git dependency in `Cargo.toml`/`Cargo.lock` (Renovate
  bumps the `console` rev without the hash), run
  `tools/update-cargo-output-hashes.sh`: it rewrites `nix/cargo-output-hashes.nix`.
  On Renovate pull requests `nix-hash-fixup.yaml` does this by itself.
  Without a hash per git source crane calls `builtins.fetchGit` during
  evaluation, which restricted evaluation (the Circus jobsets of nixos-config)
  refuses, and `nix/package.nix` fails the evaluation naming the missing source.
- Before changing CI, check for a reusable workflow or action in
  [ci-workflows](https://github.com/pschmitt/ci-workflows) and preserve the
  caller's existing behavior and check coverage.

## Releases

Before every release, try to land the open dependency PRs (Renovate,
Dependabot): `gh pr list`, merge those whose checks are green (Renovate
rebases the ones that conflict; wait for it), and let CI finish on the
resulting `main` before tagging. Leave out PRs with failing checks or major
bumps that need real work, and say which (`release-prepare` refuses while
they are open; name skipped ones in `RELEASE_SKIP_PRS="#12 #34"`).

The Home Assistant integration pins the Python client of this repo
(`custom_components/browser_daemon/manifest.json`, `browser-daemon-client==X.Y.Z`).
It is bumped preemptively: `release-prepare` (`tools/release-hooks.sh`) sets it,
together with the integration's own version, to the version being released, before
the release publishes the client to PyPI. Renovate is told to leave the package
alone, so there is no dependency PR for it to merge or wait for; if one shows up
anyway, close it.

For a Home Assistant rollout, check every installed integration that requires
`browser-daemon-client`, including HR WORKS and Microsoft Teams. Align their
dependency pins with the version being deployed and update their pinned
revisions in the Home Assistant configuration. Home Assistant installs these
requirements into one shared environment, so an older pin can replace the
client during startup. Confirm the target version is on PyPI before deploying.
After one coordinated restart, verify Home Assistant is running, each affected
config entry is loaded, and the installed Python package has the target version.

Release with `just release-prepare X.Y.Z`, then `just release-tag` (they run
`nix run github:pschmitt/ci-workflows#release`); the tag must be GPG-signed, so unlock GPG first. The
release workflow signs the browser extension, publishes it and then commits
its hashes to `browser/packages/metadata.json` on `main`. Any extension source
change needs a new version, because AMO signs each version only once.

## Home Assistant app & container image

The multi-arch container image (`ghcr.io/pschmitt/browser-daemon`, `linux/amd64`
and `linux/arm64`) is built with Nix (`nix/docker.nix`, `.#docker`) and bundles
both Chromium and Firefox with uBlock Origin. `tools/release-hooks.sh` bumps
`browser-daemon/config.yaml` alongside `Cargo.toml`, and `.github/workflows/docker.yaml`
publishes the matching `X.Y.Z` tag on GHCR when `vX.Y.Z` is tagged (and on `main`
pushes).

The app is also mirrored in `pschmitt/home-assistant-apps` (`browser-daemon/`,
referencing `ghcr.io/pschmitt/browser-daemon` without a `Dockerfile`). When
releasing or rolling out:

- Wait for `.github/workflows/docker.yaml` to publish `ghcr.io/pschmitt/browser-daemon:X.Y.Z`
  for both `amd64` and `arm64`.
- Sync any `browser-daemon/` option, translation, or doc changes to
  `pschmitt/home-assistant-apps` (Renovate tracks the `version` field in
  `browser-daemon/config.yaml` automatically from GitHub releases).
- Reload the store and update the `03ec0e81_browser-daemon` app on every Home
  Assistant instance running it, then verify the nodes are online in the mesh
  (`browser-daemon node list`).

## Python client

`python/` is published to PyPI as `browser-daemon-client` by the same release:
it has the daemon's version (`tools/release-hooks.sh` bumps `python/pyproject.toml`
with `Cargo.toml`), and the signed `vX.Y.Z` tag triggers
the `python` job of the release workflow (trusted publishing, after the
release exists). Never version or tag it on its own.

## Screenshots

The README and docs pictures (`dashboard*.png`, light and dark) come from a
throwaway demo mesh with made-up data, never from a real one, so nothing private
can end up in them: `tools/screenshots/run.sh` (see its header) starts two
nodes, seeds them and takes all four. Rerun it after a dashboard redesign.

## Code shared with rbw

rbw's browser extension and this repository share two self-contained files,
`passkey-shim.js` (the fake WebAuthn credential and the platform-authenticator
answers) and `fill-targets.js` (which input is the login's username, password
and one-time-code field). They live in rbw (`browser/extension/`) and are
vendored in `vendor/rbw/`; do not edit the copies. After a change in rbw, run
`tools/sync-rbw-shared.sh ../rbw.git` (or `tools/sync-rbw-shared.sh REF`),
which also records the rbw commit and the hashes in `vendor/rbw/REV`; CI checks
the hashes. The daemon puts the shim into its Chromium hook (`agent_passkeys.rs`),
the live view (`handoff.html`) and the node extension, and the targets into
both vault fills (`autofill.rs`, `fillLogin` in `background.js`).
