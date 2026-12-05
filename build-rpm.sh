#!/usr/bin/env bash
# Build a local RPM of Transcriber (alternative to the Flatpak).
# Requires: rpm-build (sudo dnf install rpm-build), plus the same C/GTK
# toolchain as the source build (gtk4-devel, libadwaita-devel).
set -euo pipefail
cd "$(dirname "$0")"

if ! command -v rpmbuild >/dev/null; then
    echo "rpmbuild not found — install it with:" >&2
    echo "  sudo dnf install rpm-build" >&2
    exit 1
fi

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)

# rpmbuild sandboxes may be offline: ship the crates in-tree
if [ ! -d vendor ]; then
    echo "==> vendoring crates (first time)…"
    cargo vendor vendor > /dev/null
else
    # keep the vendor dir in sync with Cargo.lock (new/updated deps)
    cargo vendor vendor > /dev/null
fi

TOPDIR="${RPM_TOPDIR:-$HOME/rpmbuild}"
mkdir -p "$TOPDIR/SOURCES"
echo "==> creating transcriber-$VERSION.tar.gz (includes vendor/, be patient)…"
tar czf "$TOPDIR/SOURCES/transcriber-$VERSION.tar.gz" \
    --exclude ./target \
    --exclude ./flatpak-build \
    --exclude ./.flatpak-builder \
    --exclude ./.git \
    --transform "s,^\.,transcriber-$VERSION," \
    .

echo "==> rpmbuild -bb…"
# --nodeps: rustup-installed cargo/rust do not provide the RPM-named packages
rpmbuild -bb --nodeps --define "_topdir $TOPDIR" build-aux/rpm/transcriber.spec

echo
echo "RPM built:"
RPM=$(ls -t "$TOPDIR"/RPMS/*/[Tt]ranscriber-[0-9]*.rpm | head -1)
echo "  $RPM"
echo
echo "Install with:"
echo "  sudo dnf install \"$RPM\""
