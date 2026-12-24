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
}

fn start_server() -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let asset_hits = Arc::new(AtomicUsize::new(0));
    let list_hits = Arc::new(AtomicUsize::new(0));
    let (ah, lh) = (asset_hits.clone(), list_hits.clone());
    let base_for_thread = base.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (ah, lh, base) = (ah.clone(), lh.clone(), base_for_thread.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, ctype, body): (&str, &str, Vec<u8>) = if path.starts_with("/repos/") {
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
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_fetch_cache_extract_and_reuse() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client = GithubClient::with_base_url(None, &fx.base).unwrap();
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
    let client = GithubClient::with_base_url(None, &fx.base).unwrap();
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
/// digest on reuse: corruption or a missing file must fail closed
/// instead of trusting a non-empty cache dir.
#[tokio::test(flavor = "multi_thread")]
async fn cached_plain_file_is_verified_on_reuse() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client = GithubClient::with_base_url(None, &fx.base).unwrap();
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

    // Corrupt the cached file on disk: next reuse must fail closed.
    std::fs::write(dest.join("plain.txt"), b"tampered\n").unwrap();
    let err = ensure_cached(&client, EnsureRequest::new(artifact.clone(), dest.clone()))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Verification);

    // Missing file in an otherwise "complete" dir: also fail closed.
    std::fs::remove_file(dest.join("plain.txt")).unwrap();
    let err = ensure_cached(&client, EnsureRequest::new(artifact, dest.clone()))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Verification);
    // TempDir drop removes the tree.
}

#[tokio::test(flavor = "multi_thread")]
async fn checksum_mismatch_fails_closed_without_installing() {
    let fx = start_server();
    let dir = tempdir();
    let dir = dir.path();
    let client = GithubClient::with_base_url(None, &fx.base).unwrap();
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
