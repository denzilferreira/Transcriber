%global app_id io.github.denzilferreira.Transcriber

Name:           Transcriber
Version:        0.3.3
Release:        1%{?dist}
Summary:        Meeting transcription and notes for PipeWire
License:        Apache-2.0
URL:            https://github.com/denzilferreira/Transcriber
Source0:        transcriber-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  pkgconf-pkg-config
BuildRequires:  gtk4-devel
BuildRequires:  libadwaita-devel
BuildRequires:  pango-devel
BuildRequires:  cairo-devel
BuildRequires:  desktop-file-utils

Requires:       pipewire
Requires:       hicolor-icon-theme

%description
Records your microphone and whatever your computer plays (through the
built-in PipeWire sink monitors, auto-detected — no loopback device to
configure), transcribes everything with any OpenAI-compatible API, and
keeps a live draft of the meeting notes on screen that grows as the
meeting proceeds. Notes and transcript are stored as Markdown.

%prep
%setup -q -n transcriber-%{version}

%build
# Build against the vendored crates so no network is required.
export CARGO_HOME="%{_builddir}/cargo"
mkdir -p "$CARGO_HOME"
cat > "$CARGO_HOME/config.toml" <<EOF
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "%{_builddir}/transcriber-%{version}/vendor"
EOF
cargo build --release --offline --locked %{?_smp_mflags}

%install
install -Dm755 target/release/transcriber %{buildroot}%{_bindir}/transcriber
install -Dm644 data/%{app_id}.desktop \
    %{buildroot}%{_datadir}/applications/%{app_id}.desktop
install -Dm644 data/%{app_id}.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
install -Dm644 data/%{app_id}.metainfo.xml \
    %{buildroot}%{_datadir}/metainfo/%{app_id}.metainfo.xml

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.desktop

%files
%license LICENSE
%doc README.md
%{_bindir}/transcriber
%{_datadir}/applications/%{app_id}.desktop
%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
%{_datadir}/metainfo/%{app_id}.metainfo.xml

%changelog
* Thu Dec 24 2026 Denzil Ferreira <denzilferreira@users.noreply.github.com> - 0.3.3-1
- Copy button now copies the summary notes instead of the transcript

* Sun Dec 06 2026 Denzil Ferreira <denzilferreira@users.noreply.github.com> - 0.3.2-1
- Transcription requests now send response_format=json, which llama-server
  and other OpenAI-compatible servers require (thanks to James Vasile)

* Sun Dec 06 2026 Denzil Ferreira <denzilferreira@users.noreply.github.com> - 0.3.1-1
- Document header keeps its full action row on desktop
- Delete stays directly reachable on mobile; other secondary actions
  move into the overflow menu only in narrow mode

* Sun Dec 06 2026 Denzil Ferreira <denzilferreira@users.noreply.github.com> - 0.3.0-1
- Fix: recording a second meeting after finishing one
- Notes are editable, with an "update with AI" instruction dialog
- Export notes as PDF (A4, paginated)
- Adaptive layout for small windows and GNOME Mobile

* Sat Dec 05 2026 Denzil Ferreira <denzilferreira@users.noreply.github.com> - 0.2.0-1
- GNOME top-bar indicator: start/stop meetings and watch elapsed time
- Preferences: folder picker for the notes directory
- Meeting view shows only the notes; window title is "Transcriber"

* Sat Dec 05 2026 Denzil Ferreira <denzilferreira@users.noreply.github.com> - 0.1.0-1
- Live draft notes while recording (no more scrolling transcript)
- Label-free transcript with echo deduplication; auto-detected devices
- First RPM package with desktop entry, icon and metainfo
