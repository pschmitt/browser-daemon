# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=7f5454cbafe6cb063bedc0b113efd2a5ca7c9208#7f5454cbafe6cb063bedc0b113efd2a5ca7c9208" =
    "sha256-/TJcu01J1/WBQu0R4uoBWHaS/Ebp7PsTxMH5/SSK0Bs=";
}
