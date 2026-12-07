#!/bin/sh
set -eu

REPO="Faelayis/t3code-jcode-acp"
VERSION="${T3CODE_JCODE_ACP_VERSION:-latest}"

if [ "$VERSION" = "latest" ]; then
  INSTALLER_URL="https://github.com/${REPO}/releases/latest/download/t3code-jcode-acp-installer.sh"
else
  case "$VERSION" in
    v*) TAG="$VERSION" ;;
    *) TAG="v$VERSION" ;;
  esac
  INSTALLER_URL="https://github.com/${REPO}/releases/download/${TAG}/t3code-jcode-acp-installer.sh"
fi

TMP_INSTALLER="$(mktemp "${TMPDIR:-/tmp}/t3code-jcode-acp-installer.XXXXXX.sh")"
cleanup() {
  rm -f "$TMP_INSTALLER"
}
trap cleanup EXIT INT TERM

if command -v curl >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -fsSL "$INSTALLER_URL" -o "$TMP_INSTALLER"
elif command -v wget >/dev/null 2>&1; then
  wget -qO "$TMP_INSTALLER" "$INSTALLER_URL"
else
  echo "Error: curl or wget is required to install t3code-jcode-acp." >&2
  exit 1
fi

sh "$TMP_INSTALLER" </dev/null

echo ""
echo "Next step: run 't3code-jcode-acp install' to configure T3 Code and J-Code MCP."
