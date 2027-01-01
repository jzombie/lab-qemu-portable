#!/usr/bin/env python3
"""Fail closed if any packaged firmware descriptor dangles.

Usage: check-firmware-descriptors.py <firmware dir>

Every fw_dir/firmware/*.json descriptor's mapping.executable.filename
and, when present, mapping["nvram-template"].filename must resolve
to an existing non-empty regular file inside fw_dir. Descriptor
paths are scrubbed basenames (scrub-qemu-firmware.py), so they
resolve relative to fw_dir. This is the check whose absence let the
QEMU 11.2 edk2-i386-vars.fd regression ship: descriptors referencing
a missing VARS template must fail the smoke test, for every arch.
"""
import json
import pathlib
import sys

if len(sys.argv) != 2:
    sys.exit("usage: check-firmware-descriptors.py <firmware dir>")
fw_dir = pathlib.Path(sys.argv[1])
if not fw_dir.is_dir():
    sys.exit(f"firmware dir {fw_dir} is not an existing directory")

fw_json_dir = fw_dir / "firmware"
descriptors = sorted(fw_json_dir.glob("*.json")) if fw_json_dir.is_dir() else []
if not descriptors:
    sys.exit(f"no firmware descriptors found under {fw_json_dir}")

base = fw_dir.resolve()
errors = []
checked = 0
for path in descriptors:
    try:
        descriptor = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as e:
        errors.append(f"{path.name}: unreadable descriptor: {e}")
        continue
    if not isinstance(descriptor, dict) or not isinstance(
        descriptor.get("mapping"), dict
    ):
        errors.append(f"{path.name}: missing mapping object")
        continue
    mapping = descriptor["mapping"]
    targets = []
    executable = mapping.get("executable")
    if isinstance(executable, dict) and executable.get("filename"):
        targets.append(executable["filename"])
    else:
        errors.append(f"{path.name}: missing mapping.executable.filename")
    nvram = mapping.get("nvram-template")
    if nvram is not None:
        if isinstance(nvram, dict) and nvram.get("filename"):
            targets.append(nvram["filename"])
        else:
            errors.append(f"{path.name}: malformed mapping.nvram-template")
    for filename in targets:
        checked += 1
        resolved = (fw_dir / filename).resolve()
        if resolved != base and base not in resolved.parents:
            errors.append(
                f"{path.name}: referenced path escapes firmware dir: {filename!r}"
            )
        elif not resolved.is_file():
            errors.append(
                f"{path.name}: referenced firmware file missing: {filename}"
            )
        elif resolved.stat().st_size == 0:
            errors.append(
                f"{path.name}: referenced firmware file is empty: {filename}"
            )
if errors:
    for error in errors:
        print(f"firmware descriptor check: {error}", file=sys.stderr)
    sys.exit(1)
print(
    f"firmware descriptors ok ({len(descriptors)} descriptor(s),"
    f" {checked} referenced file(s))"
)
