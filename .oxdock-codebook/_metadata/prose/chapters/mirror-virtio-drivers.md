The `virtio-win` mirror fetches the Fedora driver ISO, verifies its format, size, and checksum, and records the source it came from. `scripts/mirror-virtio.sh:2` `scripts/mirror-virtio.sh:6`

## What it mirrors

The driver pack is a verified mirror of the Fedora `virtio-win.iso`. `README.md:18`

It is rsynced from `stable-virtio` and SHA256 checked. `README.md:18`

Releases are tagged `drivers-YYYYMMDD`. `README.md:18`

Attach the resulting ISO as a second cdrom for headless Windows installs alongside the installer ISO and your `Autounattend.xml` drive. `README.md:18`

The weekly workflow runs this mirror and publishes the drivers release. `README.md:120`

The script itself does not publish. `scripts/mirror-virtio.sh:8`

## Mirror flow

```mermaid
flowchart LR
  Fetch[Fetch ISO via rsync or HTTPS] --> Magic[Magic and size check]
  Magic --> Hash[SHA256 sidecar]
  Hash --> Sources[SOURCES.txt record]
  Sources --> Pin[Pin stable build]
  Pin --> Release[drivers release]
```

## Fetch the ISO

The default output directory is `dist/drivers`, or `DIST_DIR` when set. `scripts/mirror-virtio.sh:11`

The source is the rsync URL for `stable-virtio/virtio-win.iso`. `scripts/mirror-virtio.sh:12`

If rsync is missing or fails, the script falls back to HTTPS. `scripts/mirror-virtio.sh:5` `scripts/mirror-virtio.sh:20-27`

A minimum size of about 10 MB guards against truncated downloads. `scripts/mirror-virtio.sh:14`

## Verify the ISO

The `file` command must report ISO 9660. `scripts/mirror-virtio.sh:30-38`

The byte count must meet the minimum floor. `scripts/mirror-virtio.sh:39-43`

A SHA256 sidecar is written next to the ISO. `scripts/mirror-virtio.sh:45-53`

The output folder ends with `virtio-win.iso`, `virtio-win.iso.sha256`, and `SOURCES.txt`. `scripts/mirror-virtio.sh:7`

## Record the source

`SOURCES.txt` stores the ISO name, both source URLs, mirror time, size, and checksum. `scripts/mirror-virtio.sh:55-62`

## Pin the stable build

The script scrapes the stable listing for the newest `virtio-win-0.1.N.iso`. `scripts/mirror-virtio.sh:70-77`

It compares the upstream size and the first 1 MiB against the mirrored ISO. `scripts/mirror-virtio.sh:84-94`

On a match it records `stable_build` in `SOURCES.txt`. `scripts/mirror-virtio.sh:96-98`

On a mismatch or missing candidate it warns and records nothing. `scripts/mirror-virtio.sh:99-104`

## Run the mirror

```bash
bash scripts/mirror-virtio.sh dist/drivers
```

The script takes an optional output directory argument. `scripts/mirror-virtio.sh:3`

Run `bash scripts/mirror-virtio.sh dist/drivers` (`scripts/mirror-virtio.sh:3`) to produce the verified ISO and source record, then attach it as a second cdrom during guest install.
