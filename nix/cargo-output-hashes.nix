# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=26de4428598364ea205a05b708c15d664ae15510#26de4428598364ea205a05b708c15d664ae15510" =
    "sha256-CtYlsdeX/pbiUm4/fvCQZjSyYWOZFQ4D1+9401y3EZ4=";
}
