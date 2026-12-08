#!/usr/bin/env python3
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

"""Compare AOSP protobufs with the pin, accounting for documented local headers."""

import argparse
import base64
import difflib
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIN = "0162af698935100a590b7359581ac8b1b80693e5"
UPSTREAM = "https://android.googlesource.com/platform/hardware/interfaces/+/"
PROTO_ROOT = "automotive/vehicle/aidl/impl/current/"
SPDX_HEADER = b"// SPDX-License-Identifier: Apache-2.0\n"


def expected_local(upstream):
    """Apply only the documented SPDX line and final-newline normalization."""
    return SPDX_HEADER + upstream.rstrip(b"\n") + b"\n"


def fetch(ref, path):
    url = UPSTREAM + urllib.parse.quote(ref, safe="/") + "/" + path + "?format=TEXT"
    with urllib.request.urlopen(url, timeout=30) as response:
        return base64.b64decode(response.read(), validate=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ref", default=PIN, help="AOSP revision or branch to compare")
    args = parser.parse_args()
    root = ROOT / "proto" / "aosp"
    files = sorted(root.rglob("*.proto"))
    if not files:
        raise RuntimeError("No vendored AOSP proto files found")

    changed = []
    for local in files:
        relative = local.relative_to(root).as_posix()
        path = PROTO_ROOT + (
            "grpc/proto/VehicleServer.proto"
            if relative == "VehicleServer.proto"
            else "proto/" + relative
        )
        remote = expected_local(fetch(args.ref, path))
        current = local.read_bytes()
        if current != remote:
            changed.append(relative)
            local_lines = current.decode("utf-8").splitlines(keepends=True)
            remote_lines = remote.decode("utf-8").splitlines(keepends=True)
            sys.stdout.writelines(
                difflib.unified_diff(
                    local_lines,
                    remote_lines,
                    fromfile="vendored/" + relative,
                    tofile=args.ref + "/" + relative + " (with documented headers)",
                )
            )
    print(f"Compared {len(files)} files against {args.ref} with documented local changes. {len(changed)} differ.")
    return 1 if changed else 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, urllib.error.URLError, ValueError) as error:
        print(f"AOSP comparison failed: {error}", file=sys.stderr)
        raise SystemExit(2) from error
