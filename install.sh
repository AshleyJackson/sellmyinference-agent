#!/usr/bin/env bash
set -euo pipefail

repo="AshleyJackson/sellmyinference-agent"
install_dir="${SMI_INSTALL_DIR:-$HOME/.local/bin}"

usage() {
  printf 'Usage: install.sh [--install-dir PATH]\n'
}

while (($#)); do
  case "$1" in
    --install-dir)
      (($# >= 2)) || { usage >&2; exit 2; }
      install_dir=$2
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      exit 2
      ;;
  esac
done

die() {
  printf 'smi-agent installer: %s\n' "$*" >&2
  exit 1
}

case "$(uname -s)" in
  Linux) platform="linux-$(uname -m)" ;;
  Darwin)
    case "$(uname -m)" in
      arm64|aarch64) platform="macos-aarch64" ;;
      x86_64) platform="macos-x86_64" ;;
      *) die "unsupported macOS architecture: $(uname -m)" ;;
    esac
    ;;
  *) die "supported platforms are Linux x86_64 and macOS x86_64/arm64" ;;
esac

case "$platform" in
  linux-x86_64|macos-x86_64|macos-aarch64) ;;
  *) die "no release is published for $platform" ;;
esac

asset="smi-agent-$platform"
base="https://github.com/$repo/releases/latest/download"
tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/smi-agent-install.XXXXXX")"
staged=""
cleanup() {
  rm -rf "$tmp_dir"
  if [[ -n "$staged" ]]; then
    rm -f "$staged"
  fi
}
trap cleanup EXIT

download() {
  local url=$1 output=$2
  if command -v curl >/dev/null 2>&1; then
    curl --fail --location --silent --show-error --retry 3 \
      --proto '=https' --proto-redir '=https' --output "$output" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget --https-only --quiet --output-document="$output" "$url"
  else
    die "install curl or wget first"
  fi
}

download "$base/SHA256SUMS" "$tmp_dir/SHA256SUMS" ||
  die "could not download the latest release checksum file"
download "$base/$asset" "$tmp_dir/$asset" ||
  die "could not download the latest $platform binary"

expected="$(
  awk -v asset="$asset" '
    $2 == asset || $2 == "*" asset {
      if (found++) exit 2
      checksum = $1
    }
    END {
      if (found != 1) exit 1
      print checksum
    }
  ' "$tmp_dir/SHA256SUMS"
)" || die "release checksum file has no unique entry for $asset"
[[ "$expected" =~ ^[[:xdigit:]]{64}$ ]] || die "release checksum is malformed"

if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp_dir/$asset" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  actual="$(shasum -a 256 "$tmp_dir/$asset" | awk '{print $1}')"
else
  die "install sha256sum or shasum first"
fi
actual_lower="$(printf '%s' "$actual" | tr 'A-F' 'a-f')"
expected_lower="$(printf '%s' "$expected" | tr 'A-F' 'a-f')"
[[ "$actual_lower" == "$expected_lower" ]] || die "downloaded binary failed SHA-256 verification"

[[ -n "$install_dir" ]] || die "installation directory must not be empty"
mkdir -p "$install_dir" || die "cannot create installation directory: $install_dir"
staged="$install_dir/.smi-agent-install.$$"
cp "$tmp_dir/$asset" "$staged" || die "cannot stage the binary in $install_dir"
chmod 0755 "$staged" || die "cannot set executable permissions"
mv -f "$staged" "$install_dir/smi-agent" || die "cannot install smi-agent to $install_dir"
staged=""

printf 'Installed smi-agent to %s/smi-agent\n' "$install_dir"
printf 'Run smi-agent install to configure the worker, start it, and enable it at boot.\n'
case ":${PATH:-}:" in
  *":$install_dir:"*) ;;
  *) printf 'Add %s to PATH to run smi-agent from any directory.\n' "$install_dir" ;;
esac
