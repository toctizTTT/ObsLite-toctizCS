#!/bin/sh
# Builds Obs Lite from its source code and installs it in Applications, on macOS 14 or later:
#
#   curl -fsSL https://raw.githubusercontent.com/25Dark25/ObsLite/main/packaging/macos/install.sh | sh
#
# Run the same command again to update. What the build needs is installed when it is missing: the
# Xcode Command Line Tools (macOS asks first) and Rust, with rustup. The latest release is built
# in a temporary folder that is removed at the end. As the app is built on this Mac and not
# downloaded, macOS does not quarantine it, so Gatekeeper opens it although it is not notarized.
#
# The app is signed ad hoc, which macOS ties to one build: after an update it asks again for the
# Screen Recording, Camera and Microphone permissions. The old ones are cleared first, as macOS
# would otherwise show them as given while refusing them.
#
#   OBSLITE_VERSION=v1.0.0    builds that release instead of the latest one; "main" builds the
#                             development version
#   OBSLITE_SOURCE=folder     builds a source folder already on disk instead of downloading one
set -eu

repo=https://github.com/25Dark25/ObsLite
bundle_id=io.github.25Dark25.ObsLite
app_name="Obs Lite.app"

say() { printf '%s\n' "$*"; }
die() { printf 'Error: %s\n' "$*" >&2; exit 1; }

check_mac() {
    [ "$(uname -s)" = Darwin ] || die "this script is for macOS."
    [ "$(id -u)" -ne 0 ] || die "run it as yourself, without sudo."
    os=$(sw_vers -productVersion)
    [ "${os%%.*}" -ge 14 ] || die "Obs Lite needs macOS 14 or later; this Mac has $os."
    free_kb=$(df -k "$HOME" | awk 'NR == 2 { print $4 }')
    [ "$free_kb" -ge 3000000 ] || die "the build needs about 3 GB of free disk space."
}

get_source() {
    if [ -n "${OBSLITE_SOURCE:-}" ]; then
        src=$(CDPATH='' cd -- "$OBSLITE_SOURCE" && pwd)
        say "Building Obs Lite from $src."
        return
    fi
    version=${OBSLITE_VERSION:-}
    if [ -z "$version" ]; then
        # The release page's redirect names the latest release, without GitHub's API limit.
        url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$repo/releases/latest") || die "could not reach GitHub."
        version=${url##*/}
        case $version in v[0-9]*) ;; *) die "no release found at $repo/releases." ;; esac
    fi
    case $version in
        main) archive="$repo/archive/refs/heads/main.tar.gz" ;;
        *) archive="$repo/archive/refs/tags/$version.tar.gz" ;;
    esac
    say "Downloading Obs Lite $version..."
    curl -fsSL -o "$tmp/source.tar.gz" "$archive" || die "could not download $archive."
    tar -xzf "$tmp/source.tar.gz" -C "$tmp"
    for dir in "$tmp"/ObsLite-*; do src=$dir; done
    [ -f "$src/packaging/macos/bundle.sh" ] || die "Obs Lite $version has no macOS version yet. To build the development version, run: curl -fsSL https://raw.githubusercontent.com/25Dark25/ObsLite/main/packaging/macos/install.sh | OBSLITE_VERSION=main sh"
}

# Only `xcode-select -p` may be asked first: the clang and xcrun stand-ins open the installer's
# window when the tools are missing.
have_tools() {
    xcode-select -p >/dev/null 2>&1 && xcrun --find clang >/dev/null 2>&1 && xcrun --show-sdk-path >/dev/null 2>&1
}

get_tools() {
    if ! have_tools; then
        # Tools that are there but do not run: Xcode whose license was never accepted, say.
        xcode-select -p >/dev/null 2>&1 && die "the developer tools in $(xcode-select -p) do not run. If Xcode's license was never accepted, run: sudo xcodebuild -license accept (or: sudo xcode-select --switch /Library/Developer/CommandLineTools)"
        say "Installing the Xcode Command Line Tools: click Install in the window macOS opens. This goes on by itself once they are installed."
        xcode-select --install >/dev/null 2>&1 || true
        tries=0
        until have_tools; do
            tries=$((tries + 1))
            [ "$tries" -le 360 ] || die "the Command Line Tools were not installed after 30 minutes. Run this again once they are."
            [ $((tries % 12)) -ne 0 ] || say "Still waiting for the Command Line Tools..."
            sleep 5
        done
    fi
    xcrun clang --version >/dev/null 2>&1 || die "clang does not run. If Xcode's license was never accepted, run: sudo xcodebuild -license accept"
}

rust_is_new_enough() {
    have=$(rustc -V 2>/dev/null | cut -d ' ' -f 2) || return 1
    [ -n "$have" ] || return 1
    have_minor=${have#*.}
    have_minor=${have_minor%%.*}
    [ "${have%%.*}" -gt "${need%%.*}" ] || { [ "${have%%.*}" -eq "${need%%.*}" ] && [ "$have_minor" -ge "$need_minor" ]; }
}

get_rust() {
    need=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' "$src/Cargo.toml" | head -n 1)
    need_minor=${need#*.}
    need_minor=${need_minor%%.*}
    PATH="$HOME/.cargo/bin:$PATH"
    export PATH
    if command -v rustup >/dev/null 2>&1; then
        # The stable toolchain for this build only: the default one is left as it is.
        rustup toolchain install stable --profile minimal </dev/null
        RUSTUP_TOOLCHAIN=stable
        export RUSTUP_TOOLCHAIN
    elif ! rust_is_new_enough; then
        say "Installing Rust with rustup..."
        curl --proto '=https' --tlsv1.2 -fsSL -o "$tmp/rustup-init.sh" https://sh.rustup.rs || die "could not download rustup."
        sh "$tmp/rustup-init.sh" -y --profile minimal --default-toolchain stable </dev/null
    fi
    rust_is_new_enough || die "Obs Lite needs Rust $need or later; $(rustc -V) is installed. Update it, or uninstall it and run this again."
}

build() {
    say "Building Obs Lite: this takes about 5 to 15 minutes."
    unset CARGO_TARGET_DIR
    # Builds the app and signs it ad hoc.
    sh "$src/packaging/macos/bundle.sh" </dev/null >/dev/null
    built="$src/target/release/$app_name"
    [ -d "$built" ] || die "the build did not make $built."
}

# The signature's requirement, which is how macOS recognizes the app it gave permissions to (an
# ad hoc signature's is implicit, and shown after a "#").
requirement() {
    codesign -d -r- "$1" 2>/dev/null | sed -n 's/^#* *designated => //p'
}

running() {
    pgrep -x -U "$(id -u)" obs-lite >/dev/null 2>&1
}

install_app() {
    if [ -w /Applications ]; then
        dest=/Applications
    else
        dest="$HOME/Applications"
        mkdir -p "$dest"
    fi
    if running; then
        say "Closing Obs Lite..."
        osascript -e 'tell application "Obs Lite" to quit' >/dev/null 2>&1 || true
        tries=0
        while running; do
            tries=$((tries + 1))
            [ "$tries" -le 60 ] || die "Obs Lite is still open. Close it and run this again."
            sleep 1
        done
    fi
    old=
    [ -d "$dest/$app_name" ] && old=$(requirement "$dest/$app_name")
    rm -rf "${dest:?}/$app_name" || die "could not replace $dest/$app_name. Delete it and run this again."
    ditto "$built" "$dest/$app_name"
    # macOS would show the old build's permissions as given while refusing them: they are cleared,
    # so that it asks for them again.
    if [ -n "$old" ] && [ "$old" != "$(requirement "$dest/$app_name")" ]; then
        for service in ScreenCapture Camera Microphone; do
            tccutil reset "$service" "$bundle_id" >/dev/null 2>&1 || true
        done
        say "As after every update, macOS asks again for the permissions Obs Lite had."
    fi
}

main() {
    check_mac
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    get_source
    get_tools
    get_rust
    build
    install_app
    say ""
    say "Obs Lite is installed in $dest. To update it, run the same command again."
    say "When it first records, macOS asks for Screen Recording permission (System Settings > Privacy & Security), then wants Obs Lite opened again."
    # Not from CI or any other run without a terminal.
    if (: </dev/tty) 2>/dev/null; then
        open "$dest/$app_name"
    fi
}

main "$@"
