# github-release-resolver

Lockfile-first GitHub Release resolver: resolve, download, SHA-256
verify, cache, and safely extract release assets. Library only: build
your own CLI on top (see
[`lab-qemu-resolver`](https://crates.io/crates/lab-qemu-resolver) for a
complete example with lockfile pinning and a `gh` passthrough).

## Usage

```rust
use github_release_resolver::{
    ensure_cached, AssetSelector, EnsureRequest, GithubClient, Ref, Repo,
};
use std::path::PathBuf;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let client = GithubClient::new(std::env::var("GITHUB_TOKEN").ok()).unwrap();
    let repo = Repo::parse("PowerShell/Win32-OpenSSH").unwrap();
    let (_release, artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("10.0.0.0p2-Preview".into()),
            &AssetSelector::Exact("OpenSSH-Win64.zip".into()),
        )
        .await
        .unwrap();
    let dest = PathBuf::from("/tmp/cache/OpenSSH");
    let fetched = ensure_cached(&client, EnsureRequest::new(artifact, dest))
        .await
        .unwrap();
    println!("cached at {}", fetched.dest_dir.display());
}
```

## How it works

- **Resolve** by exact tag, `latest`, or latest-by-tag-prefix, with
  glob asset selection.
- **Checksum trust order** is always: lock entry → API digest →
  same-release sidecar / `SHA256SUMS` → computed on first fetch
  (trust-on-first-use, only when the caller explicitly allows it).
  Unverified downloads are refused by default.
- **Download** streams with on-the-fly SHA-256; the digest is verified
  before anything is extracted, and a mismatch discards the staged file.
- **Extract** is path-safe: `../`, absolute paths, and outward-pointing
  symlinks are rejected, with a total-size cap.
- **Install** is an atomic rename under a per-destination advisory
  lock, so concurrent processes never race; a complete cache tree is
  reused with zero network.
- **HTTP** uses `reqwest` + `reqwest-drive` (SIMD single-file response
  cache for API/sidecar reads, streaming bypass for large assets);
  cache-root discovery/groups come from `cache-manager`.

## License

`github-release-resolver` is distributed under the terms of the [MIT License](https://github.com/jzombie/lab-qemu-portable/blob/main/LICENSE-MIT).
