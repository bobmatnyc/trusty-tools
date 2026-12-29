#!/usr/bin/env bash
# crate_lookup.sh — the one rule that turns a crate name into its directory.
#
# Why: each release check built `crates/<name>` itself, so none could run for
#   trusty-summarizer-convert, whose directory is workers/summarizer-convert
#   (#14506).
#
# What: a release crate is a directory with a Cargo.toml that is either
#     (a) directly under crates/, the workspace's `members` glob; or
#     (b) listed in the root Cargo.toml `[workspace] exclude` AND a workspace
#         root of its own (its manifest has a [workspace] table). A vendored
#         crate such as vendor/hnsw_rs has none, so it is never one.
#   (a) answers to its directory name and its package name; (b) answers to its
#   package name only. When neither matches, any `name = "<want>"` line in a
#   crates/ manifest does (a [[bin]] name such as `tm`).
#
#   The release name is the `<crate>` of the tag `<crate>-v<version>`: the
#   directory name for (a), the package name for (b).
#
#   crate_lookup <repo-root> <name>
#     Prints `<repo-relative-dir> <release-name>`. Returns 0 found, 1 no such
#     crate (silent), 2 undecidable: two crates match, a manifest cannot be
#     read, or the exclude list cannot be parsed (reason on stderr). A caller
#     must stop on 1 and on 2.
#   crate_release_dir <repo-root> <release-name>
#     The same, for a name taken from a tag: prints the directory, and returns
#     1 for a name that is not a release name.
#   crate_is_standalone <repo-relative-dir>
#     True for (b): cargo run at the repo root does not know the crate.
#
# Test: scripts/release_crate_lookup_selftest.sh
# Portability: bash 3.2 and bash 5; awk and grep. No cargo, no network.

# First `name` in the [package] table.
_crate_lookup_package() {
  awk '/^[[:space:]]*\[/ { p = ($0 ~ /^[[:space:]]*\[package\]/); next }
       p && /^[[:space:]]*name[[:space:]]*=[[:space:]]*"/ {
         sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; exit }' "$1"
}

# The entries of `[workspace] exclude`, one per line; exit 3 when the value is
# not a closed array of strings.
_crate_lookup_excluded() {
  awk '
    !arr && /^[[:space:]]*\[/ { ws = ($0 ~ /^[[:space:]]*\[workspace\]/); next }
    { line = $0 }
    !arr && ws && /^[[:space:]]*exclude[[:space:]]*=/ {
      sub(/^[^=]*=[[:space:]]*/, "", line)
      if (substr(line, 1, 1) != "[") { bad = 1; exit }
      line = substr(line, 2); arr = 1
    }
    arr {
      while (line != "") {
        c = substr(line, 1, 1); line = substr(line, 2)
        if (c ~ /[[:space:],]/) continue
        if (c == "#") break
        if (c == "]") { arr = 0; break }
        end = (c == "\"" || c == "\047") ? index(line, c) : 0
        if (!end) { bad = 1; exit }
        print substr(line, 1, end - 1); line = substr(line, end + 1)
      }
    }
    END { exit (bad || arr) ? 3 : 0 }' "$1"
}

_crate_lookup_error() { echo "crate-lookup: ERROR: $*" >&2; }

crate_is_standalone() { case "$1" in crates/*) return 1 ;; *) return 0 ;; esac; }

crate_lookup() {
  local root="$1" want="$2" manifest dir pkg excluded="" hits="" loose=""
  case "$want" in '' | *[!A-Za-z0-9_-]*) return 1 ;; esac

  for manifest in "$root"/crates/*/Cargo.toml; do
    [ -e "$manifest" ] || continue
    dir="${manifest%/Cargo.toml}"
    dir="${dir##*/}"
    if ! pkg="$(_crate_lookup_package "$manifest" 2> /dev/null)"; then
      _crate_lookup_error "cannot read crates/${dir}/Cargo.toml, so '${want}' is undecided."
      return 2
    fi
    if [ "$dir" = "$want" ] || [ "$pkg" = "$want" ]; then
      hits="${hits}crates/${dir} ${dir}"$'\n'
    elif grep -qE "^name[[:space:]]*=[[:space:]]*\"${want}\"" "$manifest"; then
      loose="${loose}crates/${dir} ${dir}"$'\n'
    fi
  done

  if [ -e "$root/Cargo.toml" ] && ! excluded="$(_crate_lookup_excluded "$root/Cargo.toml" 2> /dev/null)"; then
    _crate_lookup_error "cannot read [workspace] exclude in the root Cargo.toml, so '${want}' is undecided."
    return 2
  fi
  while IFS= read -r dir; do
    dir="${dir%/}"
    manifest="$root/$dir/Cargo.toml"
    [ -n "$dir" ] && [ -e "$manifest" ] || continue
    if ! pkg="$(_crate_lookup_package "$manifest" 2> /dev/null)"; then
      _crate_lookup_error "cannot read ${dir}/Cargo.toml, so '${want}' is undecided."
      return 2
    fi
    if [ "$pkg" = "$want" ] && grep -qE '^[[:space:]]*\[workspace[].]' "$manifest"; then
      case "$dir" in
        /* | *..* | *[!A-Za-z0-9._/-]*)
          _crate_lookup_error "'${dir}' in [workspace] exclude is not a plain path in this repo."
          return 2
          ;;
      esac
      hits="${hits}${dir} ${pkg}"$'\n'
    fi
  done <<< "$excluded"

  hits="${hits:-$loose}"
  hits="${hits%$'\n'}"
  case "$hits" in
    '') return 1 ;;
    *$'\n'*)
      _crate_lookup_error "'${want}' matches more than one crate:"
      sed 's/ .*//; s/^/  /' <<< "$hits" >&2
      return 2
      ;;
  esac
  printf '%s\n' "$hits"
}

crate_release_dir() {
  local found rc=0
  found="$(crate_lookup "$1" "$2")" || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  [ "${found#* }" = "$2" ] || return 1
  printf '%s\n' "${found%% *}"
}
