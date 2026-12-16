#!/usr/bin/env bash
# Install vrun from a Vaelrun GitHub Release.
#
# Works on Linux and macOS, and in Git Bash on Windows (MINGW, MSYS, CYGWIN).
# Pick the version with VAELRUN_VERSION, or the install directory with
# VAELRUN_INSTALL_DIR. The archive is downloaded over HTTPS and its SHA-256 is
# checked before anything is extracted. On Windows the archive and the
# installed vrun.exe are unblocked only after that check passes.
set -euo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

TARGET_TRIPLE=""
ARCHIVE_EXT=""
VERSION=""
WORK=""

cleanup() {
    if [ -n "$WORK" ]; then
        rm -rf "$WORK"
    fi
}
trap cleanup EXIT

die() {
    printf 'vaelrun installer: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Install vrun from a Vaelrun GitHub Release.

Usage:
  install.sh [--help | --check | --self-test]

Environment:
  VAELRUN_VERSION      Release to install, with or without the leading "v".
                       Defaults to the newest release published at
                       https://vaelrun.dev/latest.txt.
  VAELRUN_INSTALL_DIR  Directory that receives the binary.
                       VAELRUN_INSTALL_DIR overrides XDG_BIN_HOME, which
                       defaults to $HOME/.local/bin on Linux/macOS and
                       %LOCALAPPDATA%\Programs\bin
                       ($HOME/AppData/Local/Programs/bin) on Windows.
  XDG_BIN_HOME         Directory for user-installed binaries. Honored on
                       Linux, macOS, and Windows Git Bash when
                       VAELRUN_INSTALL_DIR is unset.
  ARCH                 CPU name to install for. Takes precedence over
                       VAELRUN_ARCH and the machine detection, and is
                       normalized (x86_64 to amd64, aarch64 to arm64, ...).
  VAELRUN_ARCH         CPU name used when ARCH is unset.

--help       Show this help.
--check      Print the archive this machine would install and exit.
--self-test  Run the local checksum and archive-entry checks. No network.
EOF
}

# Lowercase and map a CPU name to the four canonical names. The same table
# lives in vrun and install.ps1.
normalize_arch() {
    local value
    value=$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')
    case "$value" in
        amd64 | x86_64 | x64) printf 'amd64' ;;
        amd32 | x86 | i386 | i486 | i586 | i686 | ia32) printf 'amd32' ;;
        arm64 | aarch64 | arm64ec) printf 'arm64' ;;
        arm32 | arm | armv6 | armv6l | armv7 | armv7l | armhf) printf 'arm32' ;;
        *) printf '%s' "$value" ;;
    esac
}

# Resolve the install directory. Precedence: VAELRUN_INSTALL_DIR, then
# XDG_BIN_HOME (honored on Linux, macOS, and Windows Git Bash), then the
# platform default: %LOCALAPPDATA%\Programs\bin on Windows (converted with
# cygpath -u when available) or a $HOME-based path, else $HOME/.local/bin.
resolve_install_dir() {
    local system is_windows=0 dir
    if [ -n "${VAELRUN_INSTALL_DIR:-}" ]; then
        printf '%s' "$VAELRUN_INSTALL_DIR"
        return 0
    fi
    if [ -n "${XDG_BIN_HOME:-}" ]; then
        printf '%s' "$XDG_BIN_HOME"
        return 0
    fi
    system=$(uname -s 2>/dev/null || printf '')
    case "$system" in
        MINGW* | MSYS* | CYGWIN*) is_windows=1 ;;
    esac
    case "${TARGET_TRIPLE:-}" in
        *pc-windows-msvc*) is_windows=1 ;;
    esac
    if [ "$is_windows" = 1 ]; then
        if [ -n "${LOCALAPPDATA:-}" ]; then
            dir="${LOCALAPPDATA}/Programs/bin"
            if command -v cygpath >/dev/null 2>&1; then
                dir=$(cygpath -u "$dir") || return 1
            fi
            printf '%s' "$dir"
        else
            printf '%s' "${HOME:-}/AppData/Local/Programs/bin"
        fi
    else
        printf '%s' "${HOME:-}/.local/bin"
    fi
}

# Map the host to one of the six release triples. An unknown pair is an error.
# ARCH wins over VAELRUN_ARCH, which wins over the machine detection; the name
# is normalized before the release CPU is chosen.
detect_target() {
    local system machine platform raw cpu
    system=$(uname -s)
    machine=$(uname -m)
    case "$system" in
        Linux)
            platform=unknown-linux-gnu
            ARCHIVE_EXT=tar.gz
            ;;
        Darwin)
            platform=apple-darwin
            ARCHIVE_EXT=tar.gz
            ;;
        MINGW* | MSYS* | CYGWIN*)
            platform=pc-windows-msvc
            ARCHIVE_EXT=zip
            ;;
        *)
            die "unsupported operating system: $system ($machine)"
            ;;
    esac
    if [ -n "${ARCH:-}" ]; then
        raw=$ARCH
    elif [ -n "${VAELRUN_ARCH:-}" ]; then
        raw=$VAELRUN_ARCH
    else
        raw=$machine
    fi
    cpu=$(normalize_arch "$raw")
    case "$cpu" in
        amd64) cpu=x86_64 ;;
        arm64) cpu=aarch64 ;;
        *)
            die "unsupported platform: $system $cpu"
            ;;
    esac
    TARGET_TRIPLE="$cpu-$platform"
}

asset_name() {
    printf 'vrun-%s-%s.%s' "$VERSION" "$TARGET_TRIPLE" "$ARCHIVE_EXT"
}

normalize_version() {
    local value
    value=$1
    value=${value#v}
    if ! printf '%s' "$value" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?$'; then
        return 1
    fi
    printf '%s' "$value"
}

# Fetch a small text document. Non-HTTPS URLs and a missing curl are fatal.
fetch_text() {
    local url
    url=$1
    case "$url" in
        https://*) ;;
        *) die "refusing non-HTTPS URL: $url" ;;
    esac
    command -v curl >/dev/null 2>&1 || die "curl is required to download $url"
    curl -fsSL --proto '=https' --proto-redir '=https' \
        --connect-timeout 30 --max-time 120 "$url"
}

download_file() {
    local url out
    url=$1
    out=$2
    case "$url" in
        https://*) ;;
        *) die "refusing non-HTTPS URL: $url" ;;
    esac
    command -v curl >/dev/null 2>&1 || die "curl is required to download $url"
    curl -fsSL --proto '=https' --proto-redir '=https' \
        --connect-timeout 30 --max-time 300 -o "$out" "$url" ||
        die "cannot download $url"
}

resolve_version() {
    local url raw
    if [ -n "${VAELRUN_VERSION:-}" ]; then
        if ! VERSION=$(normalize_version "$VAELRUN_VERSION"); then
            die "VAELRUN_VERSION is not a vaelrun version: $VAELRUN_VERSION"
        fi
        return 0
    fi
    for url in \
        "https://raw.githubusercontent.com/vaelworks/vaelrun/dev/latest.txt" \
        "https://vaelrun.dev/latest.txt"; do
        if raw=$(fetch_text "$url" 2>/dev/null); then
            raw=$(printf '%s' "$raw" | tr -d '[:space:]')
            if VERSION=$(normalize_version "$raw"); then
                return 0
            fi
        fi
    done
    die "cannot determine the latest version; set VAELRUN_VERSION"
}

check_version() {
    local raw
    if [ -n "${VAELRUN_VERSION:-}" ]; then
        if ! VERSION=$(normalize_version "$VAELRUN_VERSION"); then
            die "VAELRUN_VERSION is not a vaelrun version: $VAELRUN_VERSION"
        fi
        return 0
    fi
    if [ -f "$SCRIPT_DIR/latest.txt" ]; then
        raw=$(tr -d '[:space:]' <"$SCRIPT_DIR/latest.txt")
        if ! VERSION=$(normalize_version "$raw"); then
            die "latest.txt is not a vaelrun version: $raw"
        fi
        return 0
    fi
    die "--check needs VAELRUN_VERSION or latest.txt beside install.sh"
}

# Compare the archive against its line in SHA256SUMS.txt before any extraction.
verify_checksum() {
    local archive sums name expected actual
    archive=$1
    sums=$2
    name=$3
    [ -f "$sums" ] || die "checksum file is missing: $sums"
    expected=$(awk -v wanted="$name" '$2 == wanted { print $1; exit }' "$sums")
    [ -n "$expected" ] || die "SHA256SUMS.txt has no entry for $name"
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$archive" | awk '{ print $1 }')
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "$archive" | awk '{ print $1 }')
    else
        die "no SHA-256 tool (sha256sum or shasum) is available"
    fi
    [ "$actual" = "$expected" ] ||
        die "checksum mismatch for $name: expected $expected, got $actual"
}

validate_entry() {
    local entry
    entry=$1
    case "$entry" in
        /* | [A-Za-z]:[\\/]*) die "unsafe archive entry: $entry" ;;
    esac
    case "$entry" in
        .. | ../* | */.. | */../*) die "unsafe archive entry: $entry" ;;
    esac
    case "$entry" in
        *\\..* | *..\\*) die "unsafe archive entry: $entry" ;;
    esac
}

validate_entries() {
    local entry
    while IFS= read -r entry; do
        [ -n "$entry" ] || continue
        validate_entry "$entry"
    done
}

extract_tar() {
    local archive dest listing
    archive=$1
    dest=$2
    listing=$(tar -tzf "$archive") || die "cannot list archive: $archive"
    printf '%s\n' "$listing" | validate_entries
    tar -xzf "$archive" -C "$dest" || die "cannot extract archive: $archive"
}

extract_zip() {
    local archive dest win_archive win_dest
    archive=$1
    dest=$2
    command -v powershell.exe >/dev/null 2>&1 ||
        die "powershell.exe is required to extract $archive"
    win_archive=$(to_windows_path "$archive")
    win_dest=$(to_windows_path "$dest")
    PS_ARCHIVE=$win_archive PS_DEST=$win_dest powershell.exe -NoProfile -NonInteractive -Command '
        $ErrorActionPreference = "Stop"
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = [System.IO.Compression.ZipFile]::OpenRead($env:PS_ARCHIVE)
        try {
            foreach ($entry in $zip.Entries) {
                $name = $entry.FullName
                if ([System.IO.Path]::IsPathRooted($name) -or (($name -split "[\\/]") -contains "..")) {
                    Write-Error ("unsafe archive entry: " + $name)
                    exit 3
                }
            }
        } finally {
            $zip.Dispose()
        }
        [System.IO.Compression.ZipFile]::ExtractToDirectory($env:PS_ARCHIVE, $env:PS_DEST)
    ' || die "cannot extract archive: $archive"
}

# Convert a Git Bash path to a Windows path for a native tool.
to_windows_path() {
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "$1"
    else
        printf '%s' "$1"
    fi
}

# Windows only. The caller invokes this after the checksum matches.
unblock_file() {
    local target escaped
    target=$1
    if [ -n "${VAELRUN_UNBLOCK_LOG:-}" ]; then
        printf '%s\n' "$target" >>"$VAELRUN_UNBLOCK_LOG"
        return 0
    fi
    case "${TARGET_TRIPLE:-}" in
        *pc-windows-msvc*)
            command -v powershell.exe >/dev/null 2>&1 ||
                die "powershell.exe is required to unblock $target"
            target=$(to_windows_path "$target")
            escaped=$(printf '%s' "$target" | sed "s/'/''/g")
            powershell.exe -NoProfile -NonInteractive \
                -Command "Unblock-File -LiteralPath '$escaped'" ||
                die "cannot unblock $target"
            ;;
    esac
}

# Verify, then unblock the download, extract, install one binary, unblock it.
# Nothing is extracted and nothing is unblocked until the checksum matches.
install_archive() {
    local archive sums dest name binary stage
    archive=$1
    sums=$2
    dest=$3
    name=$(basename "$archive")

    verify_checksum "$archive" "$sums" "$name"

    case "$name" in
        *.zip) binary=vrun.exe ;;
        *.tar.gz) binary=vrun ;;
        *) die "unknown archive type: $name" ;;
    esac

    unblock_file "$archive"

    stage=$(mktemp -d "${TMPDIR:-/tmp}/vaelrun-extract.XXXXXX")
    case "$name" in
        *.zip) extract_zip "$archive" "$stage" ;;
        *.tar.gz) extract_tar "$archive" "$stage" ;;
    esac
    if [ ! -f "$stage/$binary" ]; then
        rm -rf "$stage"
        die "archive does not contain $binary"
    fi

    mkdir -p "$dest"
    cp "$stage/$binary" "$dest/$binary"
    chmod 755 "$dest/$binary" 2>/dev/null || true
    rm -rf "$stage"

    unblock_file "$dest/$binary"
}

cmd_check() {
    detect_target
    check_version
    printf '%s %s\n' "$TARGET_TRIPLE" "$(asset_name)"
}

self_test() {
    local log name archive sums dest
    # Force a Windows triple so a broken order would call the unblock hook.
    TARGET_TRIPLE=x86_64-pc-windows-msvc
    WORK=$(mktemp -d "${TMPDIR:-/tmp}/vaelrun-selftest.XXXXXX")

    log="$WORK/unblock.log"
    : >"$log"
    VAELRUN_UNBLOCK_LOG=$log
    export VAELRUN_UNBLOCK_LOG

    name="vrun-0.0.0-alpha.5-x86_64-pc-windows-msvc.zip"
    archive="$WORK/$name"
    printf 'this is not an archive\n' >"$archive"
    sums="$WORK/SHA256SUMS.txt"
    printf '%064d  %s\n' 0 "$name" >"$sums"

    dest="$WORK/installed"
    mkdir -p "$dest"

    if (install_archive "$archive" "$sums" "$dest") >/dev/null 2>&1; then
        die "self-test: a mismatched checksum was accepted"
    fi
    if [ -s "$log" ]; then
        die "self-test: unblock ran before the checksum matched"
    fi
    if [ -e "$dest/vrun.exe" ]; then
        die "self-test: a mismatched checksum extracted a binary"
    fi

    if (printf '%s\n' '../escape' | validate_entries) >/dev/null 2>&1; then
        die "self-test: accepted an archive entry outside the extract directory"
    fi
    if (printf '%s\n' '/etc/passwd' | validate_entries) >/dev/null 2>&1; then
        die "self-test: accepted an absolute archive entry"
    fi
    if ! (printf '%s\n' 'vrun' | validate_entries) >/dev/null 2>&1; then
        die "self-test: rejected a safe archive entry"
    fi

    # resolve_install_dir precedence: VAELRUN_INSTALL_DIR > XDG_BIN_HOME >
    # default. Subshells with a fake HOME keep the real directories untouched.
    local fake_home="$WORK/home"
    mkdir -p "$fake_home"
    local got
    got=$(
        VAELRUN_INSTALL_DIR="$WORK/override" \
        XDG_BIN_HOME="$WORK/xdg-bin" \
        HOME="$fake_home" TARGET_TRIPLE=x86_64-unknown-linux-gnu \
            resolve_install_dir
    )
    [ "$got" = "$WORK/override" ] ||
        die "self-test: VAELRUN_INSTALL_DIR did not win over XDG_BIN_HOME: $got"
    got=$(
        VAELRUN_INSTALL_DIR="" \
        XDG_BIN_HOME="$WORK/xdg-bin" \
        HOME="$fake_home" TARGET_TRIPLE=x86_64-unknown-linux-gnu \
            resolve_install_dir
    )
    [ "$got" = "$WORK/xdg-bin" ] ||
        die "self-test: XDG_BIN_HOME was not honored: $got"
    # Default: $HOME/.local/bin off Windows; on a Windows host (MINGW/MSYS/
    # CYGWIN uname, which the TARGET_TRIPLE override above cannot change)
    # the $HOME/AppData fallback applies when LOCALAPPDATA is unset.
    case "$(uname -s)" in
        MINGW* | MSYS* | CYGWIN*)
            local expected_default="$fake_home/AppData/Local/Programs/bin"
            ;;
        *)
            local expected_default="$fake_home/.local/bin"
            ;;
    esac
    got=$(
        VAELRUN_INSTALL_DIR="" \
        XDG_BIN_HOME="" \
        LOCALAPPDATA="" \
        HOME="$fake_home" TARGET_TRIPLE=x86_64-unknown-linux-gnu \
            resolve_install_dir
    )
    [ "$got" = "$expected_default" ] ||
        die "self-test: default install dir is $got, expected $expected_default"

    printf 'install.sh self-test passed\n'
}

main() {
    case "${1:-}" in
        -h | --help)
            usage
            exit 0
            ;;
        --check)
            cmd_check
            exit 0
            ;;
        --self-test)
            self_test
            exit 0
            ;;
        "")
            ;;
        *)
            die "unknown argument: $1 (try --help)"
            ;;
    esac

    detect_target
    resolve_version

    dest=$(resolve_install_dir)
    [ -n "$dest" ] || die "install directory is empty"

    asset=$(asset_name)
    release="https://github.com/vaelworks/vaelrun/releases/download/v$VERSION"

    WORK=$(mktemp -d "${TMPDIR:-/tmp}/vaelrun-install.XXXXXX")
    download_file "$release/$asset" "$WORK/$asset"
    download_file "$release/SHA256SUMS.txt" "$WORK/SHA256SUMS.txt"
    install_archive "$WORK/$asset" "$WORK/SHA256SUMS.txt" "$dest"

    printf 'Installed vrun %s to %s\n' "$VERSION" "$dest"
    case "$TARGET_TRIPLE" in
        *pc-windows-msvc*)
            printf 'Add %s to your PATH (for example with setx or the Windows Settings app).\n' "$dest"
            ;;
        *)
            printf 'Add %s to PATH to run vrun without the full path.\n' "$dest"
            ;;
    esac
}

main "$@"
