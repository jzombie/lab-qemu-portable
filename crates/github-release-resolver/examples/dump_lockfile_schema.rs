//! Regenerate `schemas/github-release-lockfile.v1.json` from the
//! in-code spec. Run explicitly after changing `lockfile_schema()`:
//!
//! ```sh
//! cargo run -p github-release-resolver --example dump_lockfile_schema
//! ```
//!
//! Then commit the dumped file. (An example, not a test: test runs —
//! including `--include-ignored` — must never mutate the source tree;
//! the committed file is drift-gated by
//! `lockfile::tests::committed_lockfile_schema_matches_code`.)

use github_release_resolver::lockfile::lockfile_schema;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas");
    schema_seal::dump_specs_to_dir(&[lockfile_schema().clone()], &dir)?;
    Ok(())
}
