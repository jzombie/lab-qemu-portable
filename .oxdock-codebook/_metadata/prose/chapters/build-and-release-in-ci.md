The `build-qemu-portable` pipeline resolves one upstream QEMU version, fans it out across a per host build matrix, and publishes a release only when the run is full matrix and the trigger qualifies (`README.md:106-113`).

```mermaid
flowchart LR
  Resolve[Resolve upstream version] --> Select[Select platform matrix]
  Select --> Build[Build per platform]
  Build --> Package[Package portable tree]
  Package --> Smoke[Smoke test]
  Smoke --> Publish{Publish?}
  Publish -->|yes| Release[Release with checksums]
  Publish -->|no| Artifacts[Validation artifacts only]
```

## Resolve the upstream version

`resolve-qemu.sh` accepts `auto` or a pinned `X.Y.Z`, scrapes the upstream index to find the latest stable tarball, validates the pin format, and downloads `qemu-<ver>.tar.xz` into the working directory (`scripts/resolve-qemu.sh:8-27`, `scripts/resolve-qemu.sh:34-43`).

It writes `version=` and `tarball=` to `$GITHUB_OUTPUT` and `QEMU_VERSION` to `$GITHUB_ENV` when those are set (`scripts/resolve-qemu.sh:44-52`). A signature fetch that never fails the build runs as a best effort step (`scripts/resolve-qemu.sh:41-42`).

## Select the platform matrix

`select-platforms.py` reads `PIPELINE`, `WANT`, `IS_NEW`, `FORCE`, and `EVENT`, then emits a JSON matrix plus a `publish` flag and the `glibc_floor` value (`scripts/select-platforms.py:4-5`, `scripts/select-platforms.py:79-108`).

A full `all` selection publishes only when the event is not a pull request and at least one of `IS_NEW=true`, `FORCE=true`, or `EVENT=push` holds (`scripts/select-platforms.py:95-99`). Subset runs and pull requests produce validation artifacts only (`scripts/select-platforms.py:96`, `README.md:113`).

The Linux leg pins its container by digest, `ubuntu:22.04@sha256:...`, which fixes the glibc floor at 2.35 (`scripts/select-platforms.py:21-32`, `scripts/select-platforms.py:37`). That floor is fanned out through `$GITHUB_OUTPUT` so packaging, build info, and release notes stay aligned (`scripts/select-platforms.py:34-37`, `scripts/select-platforms.py:105`).

Matrix entries carry per platform build and package scripts, MSYS2 environment names for Windows, and the shared container pinned by digest for Linux (`scripts/select-platforms.py:39-76`).

## Publish or validate

Full matrix runs publish new upstream versions, forced runs, and any push to `main` that touches the pipeline (`README.md:106-113`). Releases are never overwritten: new versions take `qemu-vX.Y.Z`, rebuilds take `qemu-vX.Y.Z-<run_number>` with the commit message from the squash merge as notes (`README.md:113`).

Every artifact ships `BUILD-INFO-*.txt` provenance and `SHA256SUMS.txt` (`README.md:113`). The same shape drives wimlib via its own tags and artifacts, and never triggers QEMU (`README.md:119`).

Smoke checks run per build before release; see [run the smoke tests](chapter:verify-with-smoke-tests) for those details (`scripts/smoke-qemu.sh:4`).

## Example invocation

```bash
# Resolve the latest upstream QEMU version and download its tarball
./scripts/resolve-qemu.sh auto

# Select the full QEMU matrix and compute the publish decision
PIPELINE=qemu WANT=all EVENT=push IS_NEW=true \
  python3 scripts/select-platforms.py
```

Run `./scripts/resolve-qemu.sh auto` to resolve and download the upstream tarball, then feed its `version=` output into the matrix job (`scripts/resolve-qemu.sh:44-46`). Run `python3 scripts/select-platforms.py` with the environment variables set to preview the matrix and publish decision locally (`scripts/select-platforms.py:79-108`).
