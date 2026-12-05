#!/usr/bin/env bash
# Build and locally install the Flatpak.
# Requires: flatpak, org.flatpak.Builder, org.gnome.Sdk//50,
#           org.freedesktop.Sdk.Extension.rust-stable//25.08 (user- or system-installed).
set -euo pipefail
cd "$(dirname "$0")"

# flatpak-builder sandboxes have no network: ship the crates in-tree
if [ ! -d vendor ]; then
    echo "==> vendoring crates (first time)…"
    cargo vendor vendor > /dev/null
fi

flatpak run org.flatpak.Builder \
    --user --install --force-clean \
    flatpak-build \
    build-aux/flatpak/io.github.denzilferreira.Transcriber.json

echo
echo "Installed. Launch with:"
echo "  flatpak run io.github.denzilferreira.Transcriber"
