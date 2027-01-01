#!/usr/bin/env python3
"""Install the carried x86 EDK2 VARS template when descriptors need it.

Usage: ensure-edk2-i386-vars.py <firmware dir>

QEMU 11.2 dropped the 32-bit (IA32) EDK2 build, and with it
edk2-i386-vars.fd: the VARS template the x86_64 firmware descriptors
(50-edk2-x86_64-secure.json, 60-edk2-x86_64.json) still name as their
nvram-template. 11.2 packages therefore held edk2-x86_64-code.fd with
no VARS to pair it with, and Amd64 guests failed firmware lookup.

The backfill is descriptor-driven, not keyed on the presence of any
particular firmware file: fw_dir/firmware/*.json are parsed, and the
carried template (config/qemu/edk2-i386-vars.fd: the file shipped by
QEMU 11.1.4 pc-bios, 540672 bytes, sha256 below; byte-identical in
11.1.3) is installed only when a descriptor references
edk2-i386-vars.fd and it is missing from fw_dir. Trees whose
descriptors ship their own vars (QEMU <= 11.1, or a future rename)
are untouched.
"""
import hashlib
import json
import pathlib
import sys

EXPECTED_SHA256 = "5d2ac383371b408398accee7ec27c8c09ea5b74a0de0ceea6513388b15be5d1e"
EXPECTED_SIZE = 540672
CARRIED_NAME = "edk2-i386-vars.fd"

if len(sys.argv) != 2:
    sys.exit("usage: ensure-edk2-i386-vars.py <firmware dir>")
fw_dir = pathlib.Path(sys.argv[1])
if not fw_dir.is_dir():
    sys.exit(f"firmware dir {fw_dir} is not an existing directory")

dst = fw_dir / CARRIED_NAME
if dst.exists():
    print(f"{dst} already present, leaving as-is")
    sys.exit(0)

# Descriptor filenames are scrubbed basenames (scrub-qemu-firmware.py),
# resolved relative to fw_dir; compare on basename so an unscrubbed
# absolute path still matches.
referenced = set()
fw_json_dir = fw_dir / "firmware"
if fw_json_dir.is_dir():
    for path in sorted(fw_json_dir.glob("*.json")):
        try:
            descriptor = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as e:
            sys.exit(f"reading firmware descriptor {path}: {e}")
        if not isinstance(descriptor, dict) or not isinstance(
            descriptor.get("mapping"), dict
        ):
            sys.exit(f"firmware descriptor {path} has no mapping object")
        mapping = descriptor["mapping"]
        for key in ("executable", "nvram-template"):
            entry = mapping.get(key)
            if isinstance(entry, dict) and entry.get("filename"):
                referenced.add(pathlib.Path(entry["filename"]).name)
if CARRIED_NAME not in referenced:
    print(
        f"no firmware descriptor in {fw_dir} references {CARRIED_NAME},"
        " skipping x86 vars"
    )
    sys.exit(0)

src = (
    pathlib.Path(__file__).resolve().parent.parent
    / "config"
    / "qemu"
    / CARRIED_NAME
)
try:
    data = src.read_bytes()
except OSError as e:
    sys.exit(f"reading carried VARS template {src}: {e}")
if len(data) != EXPECTED_SIZE or hashlib.sha256(data).hexdigest() != EXPECTED_SHA256:
    sys.exit(f"carried {src} failed integrity check (size/sha256 mismatch)")
dst.write_bytes(data)
dst.chmod(0o644)
print(f"installed carried x86 VARS template {dst}")
