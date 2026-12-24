# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=2baacee34a7a58b5630db060b9a93a2d91b2b5ed#2baacee34a7a58b5630db060b9a93a2d91b2b5ed" =
    "sha256-7OACBEZUs+vr0/faBich8oEH+kP/8+qXUoJKL3yZqKA=";
}
