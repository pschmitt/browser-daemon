# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=c91301b7bc927ce3933bd323fa026eb22b55062d#c91301b7bc927ce3933bd323fa026eb22b55062d" =
    "sha256-01IomnHfCGoarfSVrgZN3Sby82x6MKzN7dogeqgf7v4=";
}
