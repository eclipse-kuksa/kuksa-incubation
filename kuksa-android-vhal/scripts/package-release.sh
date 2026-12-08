#!/bin/sh
# Copyright (c) 2026 Fouzi Djaafri
#
# See the NOTICE file(s) distributed with this work for additional
# information regarding copyright ownership.
#
# This program and the accompanying materials are made available under the
# terms of the Apache License 2.0 which is available at
# https://www.apache.org/licenses/LICENSE-2.0
#
# SPDX-License-Identifier: Apache-2.0

# Package a built binary and its generated CLI documentation in an empty directory.
set -eu
if [ "$#" -ne 3 ]; then
    echo "usage: $0 BINARY TARGET OUTPUT_DIRECTORY" >&2
    exit 2
fi
binary=$(realpath "$1")
target=$2
output=$3
root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
version=$("$binary" --version)
version=${version#vxvhal }
case "$target" in *[!A-Za-z0-9_-]*|'') echo 'invalid target' >&2; exit 2;; esac
case "$version" in *[!A-Za-z0-9._+-]*|'') echo 'invalid version' >&2; exit 2;; esac
name="vxvhal-$version-$target"
mkdir -p "$output"
output=$(CDPATH= cd -- "$output" && pwd)
stage="$output/$name"
if [ -e "$stage" ] || [ -e "$output/$name.tar.gz" ]; then
    echo "package output already exists: $name" >&2
    exit 3
fi
mkdir -p "$stage/completions" "$stage/man" "$stage/mappings"
cp "$binary" "$stage/vxvhal"
cp "$root/LICENSE" "$root/NOTICE" "$root/README.md" "$stage/"
cp "$root/mappings/default.yaml" "$stage/mappings/"
for shell in bash elvish fish powershell zsh; do
    "$binary" completions "$shell" > "$stage/completions/vxvhal.$shell"
done
"$binary" man > "$stage/man/vxvhal.1"
tar -C "$output" -czf "$output/$name.tar.gz" "$name"
printf '%s\n' "$output/$name.tar.gz"
