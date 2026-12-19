#!/bin/sh
# SPDX-License-Identifier: MIT
# Fails when the version of Cargo.toml, app-builder.json and the top entry of CHANGELOG.md differ.
# Prints the version on success.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
CARGO_V=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
JSON_V=$(sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' "$ROOT/app-builder.json" | head -1)
LOG_V=$(sed -n 's/^## \([0-9][0-9.]*\).*/\1/p' "$ROOT/CHANGELOG.md" | head -1)
[ -n "$CARGO_V" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }
if [ "$CARGO_V" != "$JSON_V" ] || [ "$CARGO_V" != "$LOG_V" ]; then
    echo "version mismatch: Cargo.toml=$CARGO_V app-builder.json=$JSON_V CHANGELOG.md=$LOG_V" >&2
    exit 1
fi
echo "$CARGO_V"
