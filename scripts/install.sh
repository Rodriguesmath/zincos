#!/bin/sh
# install.sh — one-line installer for the zincos CLI (Linux x86_64 / aarch64).
#
# Tarball name contract, produced by .github/workflows/release.yml and used
# verbatim here, in scripts/install.ps1 and in action.yml:
#
#     zincos-<tag>-<target>.tar.gz
#     zincos-<tag>-<target>.tar.gz.sha256      (sha256sum format)
#
#   <tag>    the git tag WITH its leading "v", e.g. v1.7.0   (GITHUB_REF_NAME)
#   <target> x86_64-unknown-linux-gnu | aarch64-unknown-linux-gnu
#            x86_64-unknown-linux-musl | x86_64-pc-windows-msvc
#
#   e.g. zincos-v1.7.0-x86_64-unknown-linux-gnu.tar.gz
#
# The tarball contains exactly one member, "zincos", at its root.  The .sha256
# file holds "<hex digest>  <tarball name>", so `sha256sum -c` works in place.
#
# Constraints honoured on purpose:
#   * POSIX sh only: no bashisms, no arrays, no `local`, no [[ ]].
#   * Zero external runtime deps: no jq, no python, no node.
#     Needs curl or wget, tar, and sha256sum or shasum — nothing else.
#   * Safe under `set -eu`: every expansion is quoted, every optional variable
#     is defaulted, and an empty variable can never turn into a bad path.
#
# Usage: sh install.sh [--version X] [--dir D] [--help]

set -eu

REPO="Rodriguesmath/zincos"
HOMEPAGE="https://github.com/${REPO}"

say() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

usage() {
	cat <<'EOF'
zincos installer — Linux x86_64 / aarch64 only.

Usage:
  sh install.sh [options]

Options:
  --version X    Install tag X (e.g. --version v1.7.0). Default: latest release.
  --dir D        Install into directory D. Default: $HOME/.local/bin.
  -h, --help     Print this help and exit.

Environment:
  ZINCOS_VERSION       Same as --version.
  ZINCOS_INSTALL_DIR   Same as --dir.

The download is verified against the release's .sha256 before anything is
installed; a missing or mismatching checksum aborts.

macOS is deliberately unsupported (no prebuilt binaries). Build from source
there instead:

  git clone https://github.com/Rodriguesmath/zincos.git
  cd zincos && cargo install --path .

Release assets follow: zincos-<tag>-<target>.tar.gz (+ .sha256), e.g.
  zincos-v1.7.0-x86_64-unknown-linux-gnu.tar.gz
EOF
}

# ---------------------------------------------------------------- arguments

VERSION="${ZINCOS_VERSION:-}"
INSTALL_DIR="${ZINCOS_INSTALL_DIR:-}"

while [ "$#" -gt 0 ]; do
	case "$1" in
	-h | --help)
		usage
		exit 0
		;;
	--version)
		[ "$#" -ge 2 ] || die "--version needs a value, e.g. --version v1.7.0"
		VERSION="$2"
		shift 2
		;;
	--version=*)
		VERSION="${1#--version=}"
		shift
		;;
	--dir)
		[ "$#" -ge 2 ] || die "--dir needs a value, e.g. --dir /usr/local/bin"
		INSTALL_DIR="$2"
		shift 2
		;;
	--dir=*)
		INSTALL_DIR="${1#--dir=}"
		shift
		;;
	--)
		shift
		break
		;;
	-*)
		die "unknown option: $1 (see --help)"
		;;
	*)
		die "unexpected argument: $1 (see --help)"
		;;
	esac
done

# "latest" and "v1.7.0" are the two accepted spellings; the empty string means
# "resolve the latest release".
case "$VERSION" in
"" | latest) VERSION="" ;;
esac

# ------------------------------------------------------------ prerequisites

if have curl; then
	FETCH=curl
elif have wget; then
	FETCH=wget
else
	die "curl or wget is required to download zincos (neither was found on PATH)"
fi

# ----------------------------------------------------------------- platform

detect_platform() {
	os="$(uname -s 2>/dev/null || printf 'unknown')"
	arch="$(uname -m 2>/dev/null || printf 'unknown')"

	case "$os" in
	Linux) ;;
	Darwin)
		die "macOS is not supported: zincos ships Linux and Windows binaries only.
Build it from source instead:
  git clone ${HOMEPAGE}.git
  cd zincos && cargo install --path ."
		;;
	MINGW* | MSYS* | CYGWIN*)
		die "this looks like Windows ($os): run the PowerShell installer instead:
  iwr -useb ${HOMEPAGE}/releases/latest/download/install.ps1 | iex"
		;;
	*)
		die "unsupported operating system '$os': only Linux x86_64/aarch64 is
supported here, and macOS is not supported at all. Build from source:
  git clone ${HOMEPAGE}.git
  cd zincos && cargo install --path ."
		;;
	esac

	case "$arch" in
	x86_64 | amd64) cpu=x86_64 ;;
	aarch64 | arm64) cpu=aarch64 ;;
	*)
		die "unsupported CPU architecture '$arch': zincos ships x86_64 and
aarch64 Linux builds only (macOS is not supported). Build from source:
  git clone ${HOMEPAGE}.git
  cd zincos && cargo install --path ."
		;;
	esac

	# Static musl builds exist for Alpine / minimal containers; prefer them when
	# the host libc is musl, otherwise take the glibc build.
	libc=gnu
	if ls /lib/ld-musl-*.so.1 >/dev/null 2>&1 || ls /usr/lib/ld-musl-*.so.1 >/dev/null 2>&1; then
		libc=musl
	fi

	TARGET="${cpu}-unknown-linux-${libc}"
}

# ------------------------------------------------------------- tag resolve

# Reads the redirect target of .../releases/latest. No API, no jq, no python.
resolve_latest_tag() {
	url="${HOMEPAGE}/releases/latest"
	location=""

	if [ "$FETCH" = curl ]; then
		if ! headers="$(curl -sI "$url" 2>/dev/null)"; then
			die "could not resolve the latest release: HEAD $url failed (no network?)"
		fi
	else
		if ! headers="$(wget -S --spider "$url" 2>&1)"; then
			die "could not resolve the latest release: HEAD $url failed (no network?)"
		fi
	fi

	location="$(printf '%s\n' "$headers" | tr -d '\r' | grep -i '^location:' | head -n 1 | sed 's/^[^:]*:[[:space:]]*//' || true)"

	case "$location" in
	*/tag/*) tag="${location##*/tag/}" ;;
	*) tag="" ;;
	esac

	# Drop any query/fragment and stray whitespace the header may carry.
	tag="${tag%%[?#]*}"
	tag="$(printf '%s' "$tag" | tr -d '[:space:]')"

	case "$tag" in
	v*) ;;
	*) die "could not read the latest release tag from '$location'
(set ZINCOS_VERSION=vX.Y.Z to pin a version instead)" ;;
	esac

	TAG="$tag"
}

# ------------------------------------------------------------------ helpers

# fetch_to URL DEST — non-zero exit lets the caller name the URL in the error.
fetch_to() {
	if [ "$FETCH" = curl ]; then
		curl -fsSL --retry 2 --retry-delay 1 -o "$2" "$1"
	else
		wget -q -O "$2" "$1"
	fi
}

cleanup() {
	if [ -n "${tmp:-}" ] && [ -d "$tmp" ]; then
		rm -rf "$tmp"
	fi
}

verify_sha256() {
	if have sha256sum; then
		(cd "$tmp" && sha256sum -c "${ASSET}.sha256")
	elif have shasum; then
		(cd "$tmp" && shasum -a 256 -c "${ASSET}.sha256")
	else
		die "sha256sum or shasum is required to verify the download (neither was found)"
	fi
}

# --------------------------------------------------------------------- main

detect_platform

have tar || die "tar is required to unpack the release archive"

if [ -n "$VERSION" ]; then
	case "$VERSION" in
	v*) TAG="$VERSION" ;;
	*) TAG="v${VERSION}" ;;
	esac
	BASE_URL="${HOMEPAGE}/releases/download/${TAG}"
else
	resolve_latest_tag
	BASE_URL="${HOMEPAGE}/releases/latest/download"
fi

ASSET="zincos-${TAG}-${TARGET}.tar.gz"
ASSET_URL="${BASE_URL}/${ASSET}"
SHA_URL="${ASSET_URL}.sha256"

if [ -z "$INSTALL_DIR" ]; then
	[ -n "${HOME:-}" ] || die "HOME is not set: pass --dir D or set ZINCOS_INSTALL_DIR"
	INSTALL_DIR="${HOME}/.local/bin"
fi
# Accept a literal leading ~/ when the caller quoted it.
case "$INSTALL_DIR" in
"~/"*)
	[ -n "${HOME:-}" ] || die "cannot expand ~ in --dir because HOME is not set"
	INSTALL_DIR="${HOME}/${INSTALL_DIR#"~/"}"
	;;
esac

tmp=""
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

tmp="$(mktemp -d "${TMPDIR:-/tmp}/zincos-install.XXXXXX" 2>/dev/null || true)"
if [ -z "$tmp" ] || [ ! -d "$tmp" ]; then
	tmp="${TMPDIR:-/tmp}/zincos-install.$$"
	mkdir -p "$tmp" || die "cannot create a temporary directory under ${TMPDIR:-/tmp}"
fi

say "zincos ${TAG} (${TARGET})"

if ! fetch_to "$ASSET_URL" "${tmp}/${ASSET}"; then
	die "download failed: ${ASSET_URL}
No such asset in release ${TAG}? Check ${HOMEPAGE}/releases for the
available targets, or build from source:
  git clone ${HOMEPAGE}.git
  cd zincos && cargo install --path ."
fi

if ! fetch_to "$SHA_URL" "${tmp}/${ASSET}.sha256"; then
	die "download failed: ${SHA_URL}
The release publishes a .sha256 next to every tarball and this installer will
not run an unverified binary. Check ${HOMEPAGE}/releases."
fi

if ! verify_sha256; then
	die "checksum verification FAILED for ${ASSET}
The file does not match ${SHA_URL}. Nothing was installed."
fi

mkdir -p "${tmp}/extract"
tar -xzf "${tmp}/${ASSET}" -C "${tmp}/extract" ||
	die "could not unpack ${ASSET} (corrupt archive?)"

[ -f "${tmp}/extract/zincos" ] ||
	die "unexpected archive layout: ${ASSET} does not contain 'zincos' at its root"

mkdir -p "$INSTALL_DIR" ||
	die "cannot create install directory ${INSTALL_DIR}
Try a writable directory: --dir \"\$HOME/.local/bin\""

dest="${INSTALL_DIR}/zincos"

# Idempotent: remember what we are about to replace so the re-run says so.
had_prev=""
prev=""
if [ -e "$dest" ]; then
	had_prev=1
fi
if [ -x "$dest" ]; then
	prev="$("$dest" --version 2>/dev/null | head -n 1 || true)"
fi

# Stage beside the destination, then rename: atomic replace, and safe even when
# the old binary is currently running.
staging="${dest}.new.$$"
cp "${tmp}/extract/zincos" "$staging" ||
	die "cannot write ${staging} (permissions? try --dir with a writable path)"
chmod 755 "$staging"
mv -f "$staging" "$dest" || {
	rm -f "$staging" 2>/dev/null || true
	die "cannot replace ${dest}"
}
chmod 755 "$dest"

if [ -n "$prev" ]; then
	case "$prev" in
	*"${TAG#v}"*) say "replaced ${prev} (same version reinstalled)" ;;
	*) say "replaced ${prev}" ;;
	esac
elif [ -n "$had_prev" ]; then
	say "replaced the previous binary at ${dest} (its version could not be read)"
else
	say "installed to ${dest}"
fi

"$dest" --version >/dev/null 2>&1 ||
	warn "the installed binary did not run cleanly; check '${dest} --version'"

case ":${PATH:-}:" in
*":${INSTALL_DIR}:"*)
	say "zincos is on PATH: run 'zincos --help'"
	;;
*)
	say ""
	say "zincos is not on your PATH yet. Add it:"
	say ""
	say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
	say ""
	say "Append that line to your shell profile (~/.profile, ~/.zshrc, ...) to keep it."
	;;
esac
