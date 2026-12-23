# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=fadfe0171fece262095005c3d75b0ebc575b35e3#fadfe0171fece262095005c3d75b0ebc575b35e3" =
    "sha256-58lw789Qbgrj4NJ7jworf7/yj6o4B9RGYdUPclXLyQk=";
}
