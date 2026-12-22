# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=176d0393796698eab79e72bce1bfda235d592523#176d0393796698eab79e72bce1bfda235d592523" =
    "sha256-1p15kfIyypYA5OXdytHwEszdlXnlvu6gmtAQf19fE+w=";
}
