# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=c87f4dbd2de301fcaa9840ea69044c70f5b0c6a1#c87f4dbd2de301fcaa9840ea69044c70f5b0c6a1" =
    "sha256-2gUTZX30k9o3f2ZlKhp/Us0nQV0mgriXkmhFBBetGWg=";
}
