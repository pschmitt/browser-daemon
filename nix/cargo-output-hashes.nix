# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=ace996c3c654455e18ab7703e6a065c4a5e86fda#ace996c3c654455e18ab7703e6a065c4a5e86fda" =
    "sha256-gz7UEvE/8e+6Jq/42zb8JsyF/vW51g7oXxkyxYUaoX4=";
}
