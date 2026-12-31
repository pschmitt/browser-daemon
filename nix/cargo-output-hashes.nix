# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock
# source. With them crane fetches the sources at build time; without them it
# calls builtins.fetchGit during evaluation, which restricted evaluation
# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh.
{
  "git+https://github.com/pschmitt/console?rev=33a1cc4bf9f9937d0f3294b38ca78bc687bb3608#33a1cc4bf9f9937d0f3294b38ca78bc687bb3608" =
    "sha256-6V4i9NknXkejFUo1etOe3CQL4a9Nyuxcf2aTJZz8tik=";
}
