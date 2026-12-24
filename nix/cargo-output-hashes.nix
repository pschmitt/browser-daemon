# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=89efcc1e3cec17da7d88cf7b8dc3bba5a2b37b66#89efcc1e3cec17da7d88cf7b8dc3bba5a2b37b66" =
    "sha256-XAlpYN+QCFW5CVxnix7u1nnOP01k9JhXe448Agba/iY=";
}
