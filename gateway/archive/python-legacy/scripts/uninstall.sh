#!/usr/bin/env bash
# Explicit cleanup for the MVP.  By default it only stops processes and leaves
# the official mitmproxy Redirector app/system extension installed.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

REMOVE_REDIRECTOR=0
PURGE_RUNTIME=0
ASSUME_YES=0
for arg in "$@"; do
  case "$arg" in
    --remove-redirector) REMOVE_REDIRECTOR=1 ;;
    --purge-runtime) PURGE_RUNTIME=1 ;;
    --yes) ASSUME_YES=1 ;;
    -h|--help)
      cat <<'EOF'
Usage: ./scripts/uninstall.sh [--remove-redirector] [--purge-runtime] [--yes]

Default: stop processes only.
  --remove-redirector  Remove /Applications/Mitmproxy Redirector.app and
                       uninstall the mitmproxy Network System Extension.
                       This requires admin authorization.
  --purge-runtime      Remove .runtime (logs and project-local CA).
  --yes                Do not ask for confirmation for the destructive steps.

This script never touches Clash/Mihomo, system proxy settings, VPNs, or
certificates outside this project's .runtime directory.
EOF
      exit 0 ;;
    *) die "unknown argument: $arg" ;;
  esac
done

"$ROOT/scripts/stop.sh" || true

if [[ "$REMOVE_REDIRECTOR" -eq 1 ]]; then
  if [[ "$ASSUME_YES" -ne 1 ]]; then
    echo
    echo "About to remove:"
    echo "  /Applications/Mitmproxy Redirector.app"
    echo "  System Extension: S8XHQB96PW org.mitmproxy.macos-redirector.network-extension"
    read -r -p "Continue? [y/N] " answer
    [[ "$answer" == "y" || "$answer" == "Y" ]] || exit 1
  fi
  if [[ -d "/Applications/Mitmproxy Redirector.app" ]]; then
    rm -rf "/Applications/Mitmproxy Redirector.app" || {
      warn "could not remove the app without elevation; run:"
      warn "  sudo rm -rf '/Applications/Mitmproxy Redirector.app'"
    }
  fi
  echo "Uninstalling system extension (macOS may ask for authorization)..."
  if ! systemextensionsctl uninstall S8XHQB96PW org.mitmproxy.macos-redirector.network-extension 2>&1; then
    warn "systemextensionsctl needs elevation; run:"
    warn "  sudo systemextensionsctl uninstall S8XHQB96PW org.mitmproxy.macos-redirector.network-extension"
  fi
fi

if [[ "$PURGE_RUNTIME" -eq 1 ]]; then
  rm -rf "$RUNTIME"
  echo "Removed $RUNTIME"
fi

echo "Uninstall step complete."
echo "Not touched: Clash/Mihomo, system proxy, VPN, login-keychain certificates."
echo "If you trusted the project CA, remove it with: ./scripts/untrust-ca.sh --yes"
