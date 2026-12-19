#!/usr/bin/env bash
# Regenerate nix/cargo-output-hashes.nix from the git sources in Cargo.lock.
# Run it after every change of a git dependency (Renovate bumps the rev in
# Cargo.toml and Cargo.lock but cannot compute the hash): without a hash for
# each source crane falls back to builtins.fetchGit during evaluation, which
# restricted evaluation (Circus) refuses. nix/package.nix fails the evaluation
# with the list of missing sources, so a stale file never goes unnoticed.

usage() {
  echo "Usage: $(basename "$0") [-h|--help]"
  echo
  echo "Rewrite nix/cargo-output-hashes.nix for the git sources in Cargo.lock."
}

OUTPUT="nix/cargo-output-hashes.nix"

git_sources() {
  sed -nE 's/^source = "(git\+[^"]+)"$/\1/p' Cargo.lock | sort -u
}

source_hash() {
  local source="$1"
  local url rev
  url="${source#git+}"
  url="${url%%[?#]*}"
  rev="${source##*#}"
  nix flake prefetch --json "git+${url}?rev=${rev}" | jq -er .hash
}

render() {
  local source hash
  echo "# Hashes of the git dependencies in Cargo.lock, keyed by their Cargo.lock"
  echo "# source. With them crane fetches the sources at build time; without them it"
  echo "# calls builtins.fetchGit during evaluation, which restricted evaluation"
  echo "# (Circus) refuses. Regenerate with tools/update-cargo-output-hashes.sh."
  echo "{"
  while IFS= read -r source
  do
    hash="$(source_hash "$source")" || return 1
    printf '  "%s" =\n    "%s";\n' "$source" "$hash"
  done < <(git_sources)
  echo "}"
}

main() {
  case "${1:-}" in
    -h|--help)
      usage
      return 0
      ;;
    "") ;;
    *)
      usage >&2
      return 2
      ;;
  esac

  cd "$(dirname "$0")/.." || return 1

  local tmp
  tmp="$(mktemp)" || return 1
  if ! render > "$tmp"
  then
    rm -f "$tmp"
    return 1
  fi
  nixfmt "$tmp" || {
    rm -f "$tmp"
    return 1
  }
  mv "$tmp" "$OUTPUT"
  chmod 644 "$OUTPUT"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]
then
  main "$@"
  exit "$?"
fi

# vim: set ft=sh et ts=2 sw=2 :
