# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=ba6187d9a82b084702573a39afb68c3db2c55d50#ba6187d9a82b084702573a39afb68c3db2c55d50" =
    "sha256-cELrMnCPPDUDm4ruQZ7EhDVue8Ya8+gwz3lMjBnLJKI=";
}
