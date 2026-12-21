#!/bin/sh
# Install the ManethonSega fork. With UNEARTH_VERSION, use that fork release.
# Otherwise build the fork's repair branch, or pin UNEARTH_REF to a commit.
# UNEARTH_BIN_DIR defaults to $HOME/.local/bin.

set -eu

REPO="ManethonSega/Unearth"
BIN="unearth"
BIN_DIR="${UNEARTH_BIN_DIR:-$HOME/.local/bin}"

err() {
	echo "install: $*" >&2
	exit 1
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

if [ -z "${UNEARTH_VERSION:-}" ]; then
    command -v cargo >/dev/null 2>&1 || err "Rust 1.89+ is required to build the fork"
    if [ -n "${UNEARTH_REF:-}" ]; then
        set -- --rev "$UNEARTH_REF"
    else
        set -- --branch xel/ext4-recovery-0.4.1
    fi
    cargo install --locked --git "https://github.com/$REPO.git" "$@" --root "$tmp" --bin "$BIN" "$BIN"
    mkdir -p "$BIN_DIR"
    install -m 0755 "$tmp/bin/$BIN" "$BIN_DIR/$BIN"
    echo "Installed $REPO to $BIN_DIR/$BIN"
    exit 0
fi
# --- pick a downloader --------------------------------------------------------
if command -v curl >/dev/null 2>&1; then
	dl() { curl -fsSL "$1"; }
elif command -v wget >/dev/null 2>&1; then
	dl() { wget -qO- "$1"; }
else
	err "need curl or wget"
fi
command -v tar >/dev/null 2>&1 || err "need tar"

# --- map OS/arch to a release target triple -----------------------------------
os="$(uname -s)"
arch="$(uname -m)"
case "$os" in
	Linux)
		case "$arch" in
			x86_64 | amd64) target="x86_64-unknown-linux-musl" ;;
			*) err "no prebuilt Linux binary for '$arch'; install with 'cargo install $BIN'" ;;
		esac
		;;
	Darwin)
		case "$arch" in
			arm64 | aarch64) target="aarch64-apple-darwin" ;;
			x86_64) target="x86_64-apple-darwin" ;;
			*) err "unsupported macOS arch '$arch'" ;;
		esac
		;;
	*)
		err "unsupported OS '$os'; on Windows download the .zip from https://github.com/$REPO/releases"
		;;
esac

tag="$UNEARTH_VERSION"
case "$tag" in
    *[!A-Za-z0-9._-]* | .* | -* ) err "invalid fork release tag" ;;
esac

asset="${BIN}-${tag}-${target}.tar.gz"
url="https://github.com/$REPO/releases/download/${tag}/${asset}"

# --- download, extract, install -----------------------------------------------
echo "Downloading $asset ($tag)…"
dl "$url" >"$tmp/$asset" || err "download failed: $url"
tar xzf "$tmp/$asset" -C "$tmp" || err "extract failed (corrupt or wrong asset?)"
[ -f "$tmp/$BIN" ] || err "archive did not contain '$BIN'"

mkdir -p "$BIN_DIR"
install -m 0755 "$tmp/$BIN" "$BIN_DIR/$BIN" 2>/dev/null ||
	{ cp "$tmp/$BIN" "$BIN_DIR/$BIN" && chmod 0755 "$BIN_DIR/$BIN"; }

echo "Installed $BIN $tag to $BIN_DIR/$BIN"
case ":$PATH:" in
	*":$BIN_DIR:"*) ;;
	*) echo "Note: $BIN_DIR is not on your PATH. Add it, e.g.:  export PATH=\"$BIN_DIR:\$PATH\"" ;;
esac
