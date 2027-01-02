# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=e467b8b9530981d745b4ad20b994c6d32b7fefb9#e467b8b9530981d745b4ad20b994c6d32b7fefb9" =
    "sha256-9k5MkeUilNpI4vlLrmHY9kOAipQ9Dxo+lZkxCvMsVhQ=";
}
