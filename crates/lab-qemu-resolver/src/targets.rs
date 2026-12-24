//! The lab-qemu profile's semantics: the three release streams in
//! `jzombie/lab-qemu-portable`, host-target -> asset mapping (including
//! the irregular `UCRT64`/`CLANGARM64` Windows suffixes), and the
//! extracted-tree binary names. Everything windows-headless previously
//! re-encoded per codebase lives here exactly once.

use github_release_resolver::{Error, Result};

pub const RELEASE_REPO: &str = "jzombie/lab-qemu-portable";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Component {
    Qemu,
    Wimlib,
    VirtioWin,
}

impl Component {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "qemu" => Ok(Component::Qemu),
            "wimlib" => Ok(Component::Wimlib),
            "virtio-win" | "virtio_win" | "virtio" | "drivers" => Ok(Component::VirtioWin),
            other => Err(Error::resolution(format!(
                "unknown component {other:?} (expected qemu | wimlib | virtio-win)"
            ))),
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Component::Qemu => "qemu",
            Component::Wimlib => "wimlib",
            Component::VirtioWin => "virtio-win",
        }
    }
    /// Tag-stream prefix in the lab-qemu-portable repo.
    pub fn stream_prefix(&self) -> &'static str {
        match self {
            Component::Qemu => "qemu-v",
            Component::Wimlib => "wimlib-v",
            Component::VirtioWin => "drivers-",
        }
    }
    pub fn all() -> [Component; 3] {
        [Component::Qemu, Component::Wimlib, Component::VirtioWin]
    }
    /// Cache group (under the cache root) holding this component's trees.
    pub fn cache_group(&self) -> &'static str {
        match self {
            Component::Qemu => "qemu-portable",
            Component::Wimlib => "wimlib-portable",
            Component::VirtioWin => "virtio-win",
        }
    }
    /// Targets this component publishes. wimlib has no Windows ARM64
    /// build; virtio-win.iso is target-independent (`any`).
    pub fn supported_targets(&self) -> &'static [HostTarget] {
        match self {
            Component::Qemu => &[
                HostTarget::LinuxX86_64,
                HostTarget::LinuxAarch64,
                HostTarget::MacosArm64,
                HostTarget::WindowsX86_64,
                HostTarget::WindowsAarch64,
            ],
            Component::Wimlib => &[
                HostTarget::LinuxX86_64,
                HostTarget::LinuxAarch64,
                HostTarget::MacosArm64,
                HostTarget::WindowsX86_64,
            ],
            Component::VirtioWin => &[],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostTarget {
    LinuxX86_64,
    LinuxAarch64,
    MacosArm64,
    WindowsX86_64,
    WindowsAarch64,
}

impl HostTarget {
    pub fn all() -> [HostTarget; 5] {
        [
            HostTarget::LinuxX86_64,
            HostTarget::LinuxAarch64,
            HostTarget::MacosArm64,
            HostTarget::WindowsX86_64,
            HostTarget::WindowsAarch64,
        ]
    }
    /// Canonical lockfile/CLI spelling.
    pub fn as_str(&self) -> &'static str {
        match self {
            HostTarget::LinuxX86_64 => "linux-x86_64",
            HostTarget::LinuxAarch64 => "linux-aarch64",
            HostTarget::MacosArm64 => "macos-arm64",
            HostTarget::WindowsX86_64 => "windows-x86_64",
            HostTarget::WindowsAarch64 => "windows-aarch64",
        }
    }
    pub fn is_linux(&self) -> bool {
        matches!(self, HostTarget::LinuxX86_64 | HostTarget::LinuxAarch64)
    }
    pub fn is_windows(&self) -> bool {
        matches!(self, HostTarget::WindowsX86_64 | HostTarget::WindowsAarch64)
    }
    pub fn exe_suffix(&self) -> &'static str {
        if self.is_windows() {
            ".exe"
        } else {
            ""
        }
    }

    /// Parse `--target <os-arch>` spellings, including windows-headless /
    /// workflow aliases (`win-x64`, `linux-arm64`, `darwin-arm64`, ...).
    pub fn parse(s: &str) -> Result<Self> {
        let normalized = s.trim().to_ascii_lowercase().replace(' ', "-");
        // Longest OS prefixes first; everything after `<os>-` is the arch
        // blob (`x86_64`, `x64`, `arm64`, …), so underscores in the arch
        // survive. A trailing environment segment (`win-x64-ucrt64`) is
        // tolerated by only matching the arch prefix that follows.
        const OS_PREFIXES: &[(&str, &str)] = &[
            ("windows-", "windows"),
            ("linux-", "linux"),
            ("macos-", "macos"),
            ("darwin-", "macos"),
            ("win-", "windows"),
            ("osx-", "macos"),
            ("mac-", "macos"),
        ];
        let Some((os, arch_blob)) = OS_PREFIXES
            .iter()
            .find_map(|(prefix, os)| normalized.strip_prefix(prefix).map(|rest| (*os, rest)))
        else {
            return Err(Error::resolution(format!(
                "target {s:?} is not <os>-<arch> (supported: {})",
                HostTarget::all()
                    .iter()
                    .map(|t| t.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        let arch = match arch_blob {
            rest if rest.starts_with("x86_64") || rest.starts_with("x86-64") => "x86_64",
            rest if rest.starts_with("amd64") || rest.starts_with("x64") => "x86_64",
            rest if rest.starts_with("aarch64") || rest.starts_with("arm64") => "aarch64",
            other => {
                return Err(Error::resolution(format!(
                    "unsupported target arch {other:?} in {s:?}"
                )))
            }
        };
        match (os, arch) {
            ("linux", "x86_64") => Ok(HostTarget::LinuxX86_64),
            ("linux", "aarch64") => Ok(HostTarget::LinuxAarch64),
            ("macos", "aarch64") => Ok(HostTarget::MacosArm64),
            ("windows", "x86_64") => Ok(HostTarget::WindowsX86_64),
            ("windows", "aarch64") => Ok(HostTarget::WindowsAarch64),
            ("macos", "x86_64") => Err(Error::resolution(
                "no portable builds for macOS x86_64 (Apple Silicon only)".to_string(),
            )),
            _ => Err(Error::resolution(format!("unsupported target {s:?}"))),
        }
    }

    /// This host around `std::env::consts` (windows-headless's
    /// `asset_for_host`, generalized to the full published matrix).
    pub fn host() -> Result<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => Ok(HostTarget::LinuxX86_64),
            ("linux", "aarch64") => Ok(HostTarget::LinuxAarch64),
            ("macos", "aarch64") => Ok(HostTarget::MacosArm64),
            ("windows", "x86_64") => Ok(HostTarget::WindowsX86_64),
            ("windows", "aarch64") => Ok(HostTarget::WindowsAarch64),
            (os, arch) => Err(Error::resolution(format!(
                "no portable builds for host {os}/{arch} (published: {})",
                HostTarget::all()
                    .iter()
                    .map(|t| t.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    pub fn qemu_system_name(&self) -> String {
        let arch = match self {
            HostTarget::LinuxX86_64 | HostTarget::WindowsX86_64 => "x86_64",
            _ => "aarch64",
        };
        format!("qemu-system-{arch}{}", self.exe_suffix())
    }
    pub fn qemu_img_name(&self) -> String {
        format!("qemu-img{}", self.exe_suffix())
    }
    pub fn wimlib_imagex_name(&self) -> String {
        format!("wimlib-imagex{}", self.exe_suffix())
    }
}

/// Asset-name glob for one component+target (exactly-one matched against
/// the release by the core). `None` = the stream publishes no build for
/// this target (fail closed, e.g. wimlib on Windows ARM64).
pub fn asset_pattern(component: Component, target: HostTarget) -> Option<&'static str> {
    Some(match (component, target) {
        (Component::VirtioWin, _) => "virtio-win.iso",
        (Component::Qemu, HostTarget::WindowsX86_64) => "qemu-portable-win-x64-UCRT64-*.zip",
        (Component::Qemu, HostTarget::WindowsAarch64) => "qemu-portable-win-arm64-CLANGARM64-*.zip",
        (Component::Qemu, HostTarget::LinuxX86_64) => "qemu-portable-linux-x86_64-*.tar.xz",
        (Component::Qemu, HostTarget::LinuxAarch64) => "qemu-portable-linux-aarch64-*.tar.xz",
        (Component::Qemu, HostTarget::MacosArm64) => "qemu-portable-macos-arm64-*.tar.gz",
        (Component::Wimlib, HostTarget::WindowsX86_64) => "wimlib-portable-win-x64-UCRT64-*.zip",
        (Component::Wimlib, HostTarget::WindowsAarch64) => return None,
        (Component::Wimlib, HostTarget::LinuxX86_64) => "wimlib-portable-linux-x86_64-*.tar.xz",
        (Component::Wimlib, HostTarget::LinuxAarch64) => "wimlib-portable-linux-aarch64-*.tar.xz",
        (Component::Wimlib, HostTarget::MacosArm64) => "wimlib-portable-macos-arm64-*.tar.gz",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_aliases() {
        assert_eq!(
            HostTarget::parse("win-x64").unwrap(),
            HostTarget::WindowsX86_64
        );
        assert_eq!(
            HostTarget::parse("windows-x86_64").unwrap(),
            HostTarget::WindowsX86_64
        );
        assert_eq!(
            HostTarget::parse("win-arm64").unwrap(),
            HostTarget::WindowsAarch64
        );
        assert_eq!(
            HostTarget::parse("linux-x64").unwrap(),
            HostTarget::LinuxX86_64
        );
        assert_eq!(
            HostTarget::parse("linux-arm64").unwrap(),
            HostTarget::LinuxAarch64
        );
        assert_eq!(
            HostTarget::parse("macos-arm64").unwrap(),
            HostTarget::MacosArm64
        );
        assert_eq!(
            HostTarget::parse("darwin-arm64").unwrap(),
            HostTarget::MacosArm64
        );
        assert!(HostTarget::parse("macos-x86_64").is_err());
        assert!(HostTarget::parse("plan9-mips").is_err());
        assert!(HostTarget::parse("linux").is_err());
    }

    #[test]
    fn asset_patterns_cover_matrix() {
        assert_eq!(
            asset_pattern(Component::Qemu, HostTarget::WindowsX86_64),
            Some("qemu-portable-win-x64-UCRT64-*.zip")
        );
        assert_eq!(
            asset_pattern(Component::Qemu, HostTarget::WindowsAarch64),
            Some("qemu-portable-win-arm64-CLANGARM64-*.zip")
        );
        assert_eq!(
            asset_pattern(Component::Wimlib, HostTarget::WindowsAarch64),
            None
        );
        assert_eq!(
            asset_pattern(Component::VirtioWin, HostTarget::LinuxX86_64),
            Some("virtio-win.iso")
        );
        assert_eq!(
            HostTarget::MacosArm64.qemu_system_name(),
            "qemu-system-aarch64"
        );
        assert_eq!(
            HostTarget::WindowsX86_64.qemu_system_name(),
            "qemu-system-x86_64.exe"
        );
        assert_eq!(
            HostTarget::LinuxAarch64.wimlib_imagex_name(),
            "wimlib-imagex"
        );
    }
}
