#!/bin/sh
# Install rickyard: the release binary for this machine, checked against the
# release's SHA256SUMS, as one file in ~/.local/bin.
#
#   RICKYARD_VERSION=v0.1.0   a release other than the latest
#   RICKYARD_BIN_DIR=/dir     somewhere other than ~/.local/bin
set -eu

# All of it is a function called on the last line, so a download that is cut
# short runs nothing.
main() {
  releases="${RICKYARD_RELEASES:-https://github.com/by-de-sine/rickyard/releases}"
  version="${RICKYARD_VERSION:-latest}"
  dir="${RICKYARD_BIN_DIR:-$HOME/.local/bin}"

  case "$(uname -s)" in
    Linux)  os=unknown-linux-musl ;;
    Darwin) os=apple-darwin ;;
    *) die "no build for $(uname -s); see the README for building from source" ;;
  esac
  case "$(uname -m)" in
    x86_64|amd64)  arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    *) die "no build for $(uname -m); see the README for building from source" ;;
  esac
  name="rickyard-$arch-$os.tar.gz"
  case "$version" in
    latest) from="$releases/latest/download" ;;
    *)      from="$releases/download/$version" ;;
  esac

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' HUP INT TERM
  curl -fsSL -o "$tmp/$name" "$from/$name" || die "could not download $from/$name"
  curl -fsSL -o "$tmp/SHA256SUMS" "$from/SHA256SUMS" || die "could not download $from/SHA256SUMS"
  want=$(awk -v n="$name" '$2 == n { print $1 }' "$tmp/SHA256SUMS")
  [ -n "$want" ] || die "SHA256SUMS does not list $name"
  if command -v sha256sum >/dev/null 2>&1; then
    got=$(sha256sum "$tmp/$name")
  else
    got=$(shasum -a 256 "$tmp/$name")
  fi
  got=${got%% *}
  [ "$got" = "$want" ] || die "$name does not match SHA256SUMS; nothing installed"

  tar -xzf "$tmp/$name" -C "$tmp" rickyard
  mkdir -p "$dir"
  # by rename, so a running copy is never written into
  cp "$tmp/rickyard" "$dir/.rickyard.$$"
  chmod 755 "$dir/.rickyard.$$"
  mv -f "$dir/.rickyard.$$" "$dir/rickyard"
  echo "installed $("$dir/rickyard" --version) to $dir/rickyard"
  case ":$PATH:" in
    *":$dir:"*) ;;
    *) echo "$dir is not on your PATH; add it to use rickyard by name" ;;
  esac
}

die() { echo "rickyard install: $*" >&2; exit 1; }

main "$@"
