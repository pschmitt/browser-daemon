# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=4055623850bcde6b9d8b9391ffb169f4a663b953#4055623850bcde6b9d8b9391ffb169f4a663b953" =
    "sha256-swHHcY/ke1nKcH06keBFjKX8NAvr9QhYsQ2fBCjGqsU=";
}
