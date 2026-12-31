//! `lab-qemu-resolver` binary entry point. All CLI logic lives in
//! the library (`lab_qemu_resolver::cli`); this is only a wrapper.

#[tokio::main(flavor = "multi_thread")]
async fn main() -> std::process::ExitCode {
    lab_qemu_resolver::cli::run().await
}
