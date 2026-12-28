# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=4f3cda74325ee8b452c59df97e1ffe8d52b68ebe#4f3cda74325ee8b452c59df97e1ffe8d52b68ebe" =
    "sha256-drbhrqwPdIipiCLJ/TuR23MJdDTqzc9974iW38LdE30=";
}
