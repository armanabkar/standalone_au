#!/usr/bin/env python3
"""Copy an .icns file, dropping byte-identical duplicate chunks.

Some plug-in bundles ship an ICNS container with the same image chunk
repeated (the host's bundled icon had two identical `ic10` chunks,
~300 KB of dead data). ICNS chunk types are keyed by type; keeping the
first occurrence of each byte-identical chunk preserves every image
representation while shrinking the app bundle. Exits non-zero on a
malformed container so the build script can fall back to a plain copy.
"""

import pathlib
import struct
import sys


def main() -> int:
    if len(sys.argv) != 3:
        return 1
    source, destination = (pathlib.Path(arg) for arg in sys.argv[1:3])
    data = source.read_bytes()
    if len(data) < 8 or data[:4] != b"icns":
        return 1

    output = bytearray(data[:8])
    seen: set[bytes] = set()
    position = 8
    chunks = 0
    while position < len(data):
        if position + 8 > len(data):
            return 1
        length = struct.unpack_from(">I", data, position + 4)[0]
        if length < 8 or position + length > len(data):
            return 1
        chunk = data[position : position + length]
        if chunk not in seen:
            seen.add(chunk)
            output.extend(chunk)
            chunks += 1
        position += length
    if position != len(data) or chunks == 0:
        return 1

    # The ICNS header carries the total file length; update it after
    # dropping chunks or iconutil/Finder reject the container.
    output[4:8] = struct.pack(">I", len(output))
    destination.write_bytes(output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
