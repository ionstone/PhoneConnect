#!/bin/sh
set -eu

# Cargo separates encoded flags with a unit separator, so paths can contain spaces.
separator=$(printf '\037')
flags=${CARGO_ENCODED_RUSTFLAGS-}
if [ -z "${CARGO_ENCODED_RUSTFLAGS+x}" ] && [ -n "${RUSTFLAGS:-}" ]; then
  flags=$(printf '%s' "$RUSTFLAGS" | tr -s '[:space:]' "$separator")
fi

remap_path() {
  flags="${flags:+$flags$separator}--remap-path-prefix=$1=$2"
}

# rustc applies the last matching prefix first.
remap_path "$HOME" /home/builder
remap_path "${CARGO_HOME:-$HOME/.cargo}" /cargo
remap_path "$(pwd -P)" /src/PhoneConnect
export CARGO_ENCODED_RUSTFLAGS="$flags"

exec tauri build "$@"
