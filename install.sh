#!/bin/sh
# playdown-remote installer — detects OS/arch, grabs the latest release
# binary, and puts it on your PATH.
#   curl -fsSL https://raw.githubusercontent.com/z-alamsyah/playdown-remote/main/install.sh | sh
set -e

REPO="z-alamsyah/playdown-remote"

case "$(uname -s)" in
  Darwin) os=darwin ;;
  Linux)  os=linux ;;
  *) echo "Unsupported OS: $(uname -s) (macOS/Linux only)"; exit 1 ;;
esac
case "$(uname -m)" in
  arm64|aarch64) arch=arm64 ;;
  x86_64|amd64)  arch=x64 ;;
  *) echo "Unsupported architecture: $(uname -m)"; exit 1 ;;
esac
# uname says x86_64 on Apple Silicon too in a shell that runs under Rosetta.
if [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ]; then arch=arm64; fi

# The newest release with a binary for this platform. Not every release has
# one, so look further back when the latest has none.
URL=""
for from in /latest '?per_page=30'; do
  URL=$(curl -fsSL "https://api.github.com/repos/$REPO/releases$from" \
    | grep -o "https://[^\"]*/playdown-remote-v[^\"/]*-$os-$arch\.tar\.gz\"" | sed -n 1p | tr -d '"')
  [ -z "$URL" ] || break
done
[ -n "$URL" ] || { echo "No binary for $os-$arch in the recent releases."; exit 1; }
ASSET=${URL##*/}
TAG=${URL%/*}
TAG=${TAG##*/}

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
echo "Downloading $ASSET…"
curl -fsSL "$URL" -o "$TMP/$ASSET"
tar -C "$TMP" -xzf "$TMP/$ASSET"

DEST="/usr/local/bin"
if [ ! -w "$DEST" ]; then
  DEST="$HOME/.local/bin"
  mkdir -p "$DEST"
fi
install -m 755 "$TMP/playdown-remote" "$DEST/playdown-remote"

echo "Installed playdown-remote $TAG → $DEST/playdown-remote"
case ":$PATH:" in
  *":$DEST:"*) echo "Run: playdown-remote" ;;
  *) echo "NOTE: $DEST is not on your PATH — add this to your shell profile:"
     echo "  export PATH=\"$DEST:\$PATH\"" ;;
esac
