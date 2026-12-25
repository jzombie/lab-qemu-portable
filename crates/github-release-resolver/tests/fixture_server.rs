//! Integration tests against a local loopback fixture server: live
//! resolve (exact + sidecar-checksum), streaming fetch, verify, atomic
//! cache, safe extraction (.tar.gz and .tar.xz), cache reuse with no
//! second download, and checksum-mismatch fail-closed. `cargo test`
//! never touches the real network (loopback only).

use github_release_resolver::{
    ensure_cached, sha256_hex, AssetSelector, EnsureRequest, ErrorKind, GithubClient, Ref, Repo,
};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const TGZ: &[u8] = include_bytes!("fixtures/hello.tar.gz");
const TXZ: &[u8] = include_bytes!("fixtures/hello.tar.xz");
const PLAIN: &[u8] = b"plain-data\n";

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

struct Fixture {
    base: String,
    asset_hits: Arc<AtomicUsize>,
    list_hits: Arc<AtomicUsize>,
    /// Commit behind the lightweight fixture tag `v-light`.
    light_sha: String,
    /// Tag object of the annotated fixture tag `v-annot` (not a commit).
    annot_tag_sha: String,
    /// Commit `v-annot` ultimately dereferences to.
    annot_commit_sha: String,
}

fn start_server() -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let asset_hits = Arc::new(AtomicUsize::new(0));
    let list_hits = Arc::new(AtomicUsize::new(0));
    let (ah, lh) = (asset_hits.clone(), list_hits.clone());
    let base_for_thread = base.clone();
    // Git-object fixture SHAs (40-hex each): `v-light` points straight
    // at `light_sha`; `v-annot` points at the tag object `annot_tag_sha`,
    // which points at `annot_commit_sha`; `v-loop` is a cyclic tag chain.
    let light_sha = "c".repeat(40);
    let annot_tag_sha = "d".repeat(40);
    let annot_commit_sha = "e".repeat(40);
    let loop_tag_sha = "f".repeat(40);
    let (light_c, annot_tag_c, annot_commit_c, loop_c) = (
        light_sha.clone(),
        annot_tag_sha.clone(),
        annot_commit_sha.clone(),
        loop_tag_sha.clone(),
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (ah, lh, base) = (ah.clone(), lh.clone(), base_for_thread.clone());
            let (light_c, annot_tag_c, annot_commit_c, loop_c) = (
                light_c.clone(),
                annot_tag_c.clone(),
                annot_commit_c.clone(),
                loop_c.clone(),
            );
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let git_ref = "/repos/o/r/git/ref/tags/";
                let (status, ctype, body): (&str, &str, Vec<u8>) = if path
                    == format!("{git_ref}v-light")
                    || path == format!("{git_ref}rel/v1")
                {
                    // Lightweight tags (and a nested-slash tag): the ref
                    // object is the commit itself.
                    let json = format!(
                        r#"{{"ref":"refs/tags/x","object":{{"sha":"{light_c}","type":"commit","url":"{base}/git/commits/{light_c}"}}}}"#
                    );
                    ("200 OK", "application/json", json.into_bytes())
                } else if path == format!("{git_ref}v-annot") {
                    // Annotated tag: the ref object is a tag object; the
                    // client must follow git/tags/<sha> to the commit.
                    let json = format!(
                        r#"{{"ref":"refs/tags/v-annot","object":{{"sha":"{annot_tag_c}","type":"tag","url":"{base}/git/tags/{annot_tag_c}"}}}}"#
                    );
                    ("200 OK", "application/json", json.into_bytes())
                } else if path == format!("/repos/o/r/git/tags/{annot_tag_c}") {
                    let json = format!(
                        r#"{{"sha":"{annot_tag_c}","tag":"v-annot","object":{{"sha":"{annot_commit_c}","type":"commit","url":"{base}/git/commits/{annot_commit_c}"}}}}"#
                    );
                    ("200 OK", "application/json", json.into_bytes())
                } else if path == format!("{git_ref}v-loop")
                    || path == format!("/repos/o/r/git/tags/{loop_c}")
                {
                    // Cyclic annotated chain: dereferencing must hit the
                    // client's hop cap and fail, never loop forever.
                    let json = format!(
                        r#"{{"object":{{"sha":"{loop_c}","type":"tag","url":"{base}/git/tags/{loop_c}"}}}}"#
                    );
                    ("200 OK", "application/json", json.into_bytes())
                } else if path.starts_with("/repos/") {
                    lh.fetch_add(1, Ordering::Relaxed);
                    let tgz_hash = sha256_hex(TGZ);
                    let plain_hash = sha256_hex(PLAIN);
                    let json = format!(
                        r#"[{{"tag_name":"v1","draft":false,"prerelease":false,"published_at":"2026-01-01T00:00:00Z","assets":[{{"name":"hello.tar.gz","size":{},"browser_download_url":"{base}/dl/hello.tar.gz","digest":"sha256:{tgz_hash}"}},{{"name":"plain.txt","size":{},"browser_download_url":"{base}/dl/plain.txt","digest":"sha256:{plain_hash}"}}]}},{{"tag_name":"v2","draft":false,"prerelease":false,"published_at":"2026-01-02T00:00:00Z","assets":[{{"name":"hello.tar.xz","size":{},"browser_download_url":"{base}/dl/hello.tar.xz"}},{{"name":"SHA256SUMS.txt","size":10,"browser_download_url":"{base}/dl/SHA256SUMS.txt"}}]}}]"#,
                        TGZ.len(),
                        PLAIN.len(),
                        TXZ.len()
                    );
                    ("200 OK", "application/json", json.into_bytes())
                } else if path == "/dl/hello.tar.gz" {
                    ah.fetch_add(1, Ordering::Relaxed);
                    ("200 OK", "application/gzip", TGZ.to_vec())
                } else if path == "/dl/plain.txt" {
                    ah.fetch_add(1, Ordering::Relaxed);
                    ("200 OK", "text/plain", PLAIN.to_vec())
                } else if path == "/dl/hello.tar.xz" {
                    ah.fetch_add(1, Ordering::Relaxed);
                    ("200 OK", "application/x-xz", TXZ.to_vec())
                } else if path == "/dl/SHA256SUMS.txt" {
                    (
                        "200 OK",
                        "text/plain",
                        format!("{}  hello.tar.xz\n", sha256_hex(TXZ)).into_bytes(),
                    )
                } else {
                    ("404 Not Found", "text/plain", b"nope".to_vec())
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nETag: \"fixture1\"\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    Fixture {
        base,
        asset_hits,
        list_hits,
        light_sha,
        annot_tag_sha,
        annot_commit_sha,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_fetch_cache_extract_and_reuse() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();

    // Exact resolve (API-digest checksum), fetch, extract.
    let (_rel, artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    assert_eq!(artifact.sha256.as_deref(), Some(sha256_hex(TGZ).as_str()));
    assert!(
        fx.list_hits.load(Ordering::Relaxed) >= 1,
        "release list should be fetched"
    );
    let dest = dir.join("cache/hello-v1");
    let fetched = ensure_cached(&client, EnsureRequest::new(artifact.clone(), dest.clone()))
        .await
        .unwrap();
    assert!(!fetched.already_cached);
    assert_eq!(
        std::fs::read(dest.join("hello.txt")).unwrap(),
        b"hello resolver\n"
    );
    assert!(dest.join("bin/tool").exists());
    assert!(dest.join(".artifact/hello.tar.gz").is_file());

    // Second ensure: complete cache reused, no second asset download.
    let hits_before = fx.asset_hits.load(Ordering::Relaxed);
    let again = ensure_cached(&client, EnsureRequest::new(artifact, dest.clone()))
        .await
        .unwrap();
    assert!(again.already_cached);
    assert_eq!(fx.asset_hits.load(Ordering::Relaxed), hits_before);

    // .tar.xz via SHA256SUMS sidecar checksum (no API digest on asset).
    let (_rel2, artifact2) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v2".into()),
            &AssetSelector::Exact("hello.tar.xz".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        artifact2.checksum_source.map(|s| s.as_str()),
        Some("sha256sums"),
        "checksum should come from SHA256SUMS.txt"
    );
    let dest2 = dir.join("cache/hello-v2");
    ensure_cached(&client, EnsureRequest::new(artifact2, dest2.clone()))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dest2.join("hello.txt")).unwrap(),
        b"hello resolver\n"
    );

    // TempDir drop removes the tree.
}

/// Cold-cache install when the caller pre-created the (empty) leaf dest
/// dir: the profile layer used to ensure_dir the leaf, and the final
/// rename onto an existing directory fails on Windows (works by luck
/// on Unix). ensure_cached must absorb the empty dir on every platform.
#[tokio::test(flavor = "multi_thread")]
async fn cold_cache_into_precreated_empty_dest_dir() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();
    let (_rel, artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    let dest = dir.join("cache/hello-cold");
    std::fs::create_dir_all(&dest).unwrap(); // pre-created, empty
    let fetched = ensure_cached(&client, EnsureRequest::new(artifact, dest.clone()))
        .await
        .unwrap();
    assert!(!fetched.already_cached);
    assert_eq!(
        std::fs::read(dest.join("hello.txt")).unwrap(),
        b"hello resolver\n"
    );
    // TempDir drop removes the tree.
}

/// Cached plain (non-archive) files are re-hashed against the expected
/// digest on reuse: a corrupt file is wiped under the install lock and
/// self-heals via a fresh verified download — unverified bytes are
/// never returned as a cache hit.
#[tokio::test(flavor = "multi_thread")]
async fn cached_plain_file_is_verified_on_reuse() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();
    let (_rel, artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("plain.txt".into()),
        )
        .await
        .unwrap();
    let dest = dir.join("cache/plain-v1");
    let fetched = ensure_cached(&client, EnsureRequest::new(artifact.clone(), dest.clone()))
        .await
        .unwrap();
    assert!(!fetched.already_cached);
    assert_eq!(std::fs::read(dest.join("plain.txt")).unwrap(), PLAIN);

    // Reuse: verified against the digest, no re-download.
    let hits_before = fx.asset_hits.load(Ordering::Relaxed);
    let again = ensure_cached(&client, EnsureRequest::new(artifact.clone(), dest.clone()))
        .await
        .unwrap();
    assert!(again.already_cached);
    assert_eq!(fx.asset_hits.load(Ordering::Relaxed), hits_before);

    // Corrupt the cached file on disk: next reuse must NOT trust it —
    // under the install lock it is wiped and refetched verified.
    std::fs::write(dest.join("plain.txt"), b"tampered\n").unwrap();
    let healed = ensure_cached(&client, EnsureRequest::new(artifact.clone(), dest.clone()))
        .await
        .unwrap();
    assert!(!healed.already_cached, "corrupt cache must refetch");
    assert_eq!(std::fs::read(dest.join("plain.txt")).unwrap(), PLAIN);

    // Missing file: the strict completeness gate treats the dest as
    // incomplete (marker alone is not enough for plain files) and
    // self-heals via a fresh verified download.
    std::fs::remove_file(dest.join("plain.txt")).unwrap();
    let healed = ensure_cached(&client, EnsureRequest::new(artifact, dest.clone()))
        .await
        .unwrap();
    assert!(!healed.already_cached);
    assert_eq!(std::fs::read(dest.join("plain.txt")).unwrap(), PLAIN);
    // TempDir drop removes the tree.
}

/// Native multi-process locking (simd-r-drive 0.18): while client A
/// holds its store (and the store's exclusive sidecar lock), client B
/// on the same cache file gets `DataStoreError::Locked` from
/// `DataStore::open` and must fall back to a process-scoped store —
/// resolving successfully without blocking, panicking (DriveCache::new
/// would panic on Locked), or sharing A's mmap'd file. A separate
/// open() conflicts even within one process, exercising the same path
/// a competing process hits.
#[tokio::test(flavor = "multi_thread")]
async fn contended_cache_file_falls_back_to_process_scoped() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let cache_file = dir.join("reqwest-drive.bin");
    let client_a = GithubClient::with_cache_file(None, &fx.base, &cache_file).unwrap();
    let client_b = GithubClient::with_cache_file(None, &fx.base, &cache_file).unwrap();
    let repo = Repo::parse("o/r").unwrap();
    let (_rel, artifact) = client_b
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    assert_eq!(artifact.sha256.as_deref(), Some(sha256_hex(TGZ).as_str()));
    drop(client_b);
    // A is unaffected and still resolves through its persistent store.
    let (_rel, artifact) = client_a
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    assert_eq!(artifact.sha256.as_deref(), Some(sha256_hex(TGZ).as_str()));
    drop(client_a);
    // Dropping A released simd-r-drive's native sidecar lock: the
    // persistent file opens again instead of degrading to fallback.
    assert!(simd_r_drive::DataStore::open(&cache_file).is_ok());
    // TempDir drop removes the tree.
}

/// Strict completeness gate: a non-empty dest with neither a kept
/// archive nor a valid marker is NOT a cache hit. A stray junk file
/// must not suppress the download — the incomplete tree is replaced
/// by a fresh verified install.
#[tokio::test(flavor = "multi_thread")]
async fn nonempty_incomplete_dest_is_replaced_not_trusted() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();
    let (_rel, artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    let dest = dir.join("cache/hello-stray");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("junk.txt"), b"not a cache").unwrap();
    let hits_before = fx.asset_hits.load(Ordering::Relaxed);
    let fetched = ensure_cached(&client, EnsureRequest::new(artifact.clone(), dest.clone()))
        .await
        .unwrap();
    assert!(!fetched.already_cached, "stray-only dest must not be a hit");
    assert!(
        fx.asset_hits.load(Ordering::Relaxed) > hits_before,
        "a fresh download must have happened"
    );
    assert_eq!(
        std::fs::read(dest.join("hello.txt")).unwrap(),
        b"hello resolver\n"
    );
    assert!(!dest.join("junk.txt").exists(), "stale dest replaced");
    assert!(dest.join(".artifact/hello.tar.gz").is_file());

    // Marker alone is not a hit either: without the kept archive the
    // destination is incomplete and gets replaced by a fresh install.
    std::fs::remove_dir_all(dest.join(".artifact")).unwrap();
    let refetched = ensure_cached(&client, EnsureRequest::new(artifact, dest.clone()))
        .await
        .unwrap();
    assert!(!refetched.already_cached);
    assert!(dest.join(".artifact/hello.tar.gz").is_file());
    assert_eq!(
        std::fs::read(dest.join("hello.txt")).unwrap(),
        b"hello resolver\n"
    );
    // TempDir drop removes the tree.
}

/// A crafted asset name (`../`, absolute, drive prefix) must be
/// rejected at the ensure_cached entry — before any file is created
/// or truncated outside the staging dir.
#[tokio::test(flavor = "multi_thread")]
async fn traversal_asset_name_is_rejected_before_any_write() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();
    let (_rel, mut artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    let hits_before = fx.asset_hits.load(Ordering::Relaxed);
    for bad in [
        "../evil.tar.gz",
        "../../evil",
        "/abs/evil.tar.gz",
        "a/b.tar.gz",
        "..",
        "",
    ] {
        artifact.asset = bad.to_string();
        let dest = dir.join("cache/evil-dest");
        let err = ensure_cached(&client, EnsureRequest::new(artifact.clone(), dest.clone()))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Resolution, "asset {bad:?}");
        assert!(!dest.exists(), "no dest created for asset {bad:?}");
    }
    assert_eq!(
        fx.asset_hits.load(Ordering::Relaxed),
        hits_before,
        "rejected assets must never reach the network/download path"
    );
    // TempDir drop removes the tree.
}

/// `required_files`: a complete-looking tree (kept archive + marker)
/// whose extracted files were deleted is NOT a hit — it self-heals.
#[tokio::test(flavor = "multi_thread")]
async fn missing_required_files_self_heal() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();
    let (_rel, artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    let dest = dir.join("cache/hello-req");
    let mut req = EnsureRequest::new(artifact.clone(), dest.clone());
    req.required_files = vec![vec![std::path::PathBuf::from("hello.txt")]];
    let fetched = ensure_cached(&client, req).await.unwrap();
    assert!(!fetched.already_cached);

    // Delete the extracted file; archive + marker remain.
    std::fs::remove_file(dest.join("hello.txt")).unwrap();
    let mut req = EnsureRequest::new(artifact.clone(), dest.clone());
    req.required_files = vec![vec![std::path::PathBuf::from("hello.txt")]];
    let healed = ensure_cached(&client, req).await.unwrap();
    assert!(!healed.already_cached, "missing required file must refetch");
    assert_eq!(
        std::fs::read(dest.join("hello.txt")).unwrap(),
        b"hello resolver\n"
    );

    // With the file present again it is a hit.
    let mut req = EnsureRequest::new(artifact, dest.clone());
    req.required_files = vec![vec![std::path::PathBuf::from("hello.txt")]];
    let again = ensure_cached(&client, req).await.unwrap();
    assert!(again.already_cached);
    // TempDir drop removes the tree.
}

#[tokio::test(flavor = "multi_thread")]
async fn checksum_mismatch_fails_closed_without_installing() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();
    let (_rel, artifact) = client
        .resolve_release(
            &repo,
            &Ref::Exact("v1".into()),
            &AssetSelector::Exact("hello.tar.gz".into()),
        )
        .await
        .unwrap();
    let dest = dir.join("cache/hello-bad");
    let mut req = EnsureRequest::new(artifact, dest.clone());
    req.expected_sha256 = Some("0".repeat(64));
    let err = ensure_cached(&client, req).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Verification);
    assert!(!dest.exists(), "mismatched artifact must not be installed");
    // No staging litter left in the cache parent.
    let parent = dir.join("cache");
    if parent.exists() {
        for e in std::fs::read_dir(&parent).unwrap().flatten() {
            assert!(
                !e.file_name().to_string_lossy().starts_with(".staging-"),
                "staging dir leaked: {:?}",
                e.path()
            );
        }
    }
    // TempDir drop removes the tree.
}

/// Tag → commit resolution: lightweight tags resolve in one hop,
/// annotated tags are dereferenced (`object.type == "tag"` → follow
/// `git/tags/<sha>`), nested-slash tags keep their separator, and
/// missing/cyclic/empty tags fail as resolution errors (never a
/// hang, never an unrelated object's SHA).
#[tokio::test(flavor = "multi_thread")]
async fn resolve_tag_commit_lightweight_annotated_and_errors() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client =
        GithubClient::with_cache_file(None, &fx.base, &dir.join("reqwest-drive.bin")).unwrap();
    let repo = Repo::parse("o/r").unwrap();

    assert_eq!(
        client.resolve_tag_commit(&repo, "v-light").await.unwrap(),
        fx.light_sha
    );
    let annotated = client.resolve_tag_commit(&repo, "v-annot").await.unwrap();
    assert_eq!(annotated, fx.annot_commit_sha);
    assert_ne!(
        annotated, fx.annot_tag_sha,
        "annotated tag must dereference to the commit, not the tag object"
    );
    assert_eq!(
        client.resolve_tag_commit(&repo, "rel/v1").await.unwrap(),
        fx.light_sha,
        "nested-slash tags resolve through the same ref path"
    );

    for bad in ["v-missing", "v-loop", ""] {
        let err = client.resolve_tag_commit(&repo, bad).await.unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Resolution, "tag {bad:?}: {err}");
    }
    // TempDir drop removes the tree.
}
