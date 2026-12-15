//! R12: Cross-platform OS + CPU architecture partner binary capability matrix.
//!
//! Single source of truth for which FEM partner integrations can run on each
//! `(os, arch)` pair — enabling native Linux (`x86_64`, `aarch64`, `armv7`) and
//! multi-arch Docker (`linux/amd64`, `linux/arm64`, `linux/arm/v7`) builds while
//! gracefully gating Windows-only partners (e.g. Olostep `setup.exe`, SpaceAcres
//! desktop GUI) without crashing or penalising the PoC multiplier denominator.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetOs {
    Windows,
    Linux,
    MacOs,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetArch {
    X86_64,
    Aarch64,
    Armv7,
    Other,
}

impl TargetOs {
    pub fn current() -> Self {
        Self::from_const(std::env::consts::OS)
    }

    pub fn from_const(os: &str) -> Self {
        match os {
            "windows" => Self::Windows,
            "linux" => Self::Linux,
            "macos" => Self::MacOs,
            _ => Self::Other,
        }
    }
}

impl TargetArch {
    pub fn current() -> Self {
        Self::from_const(std::env::consts::ARCH)
    }

    pub fn from_const(arch: &str) -> Self {
        match arch {
            "x86_64" | "amd64" => Self::X86_64,
            "aarch64" | "arm64" => Self::Aarch64,
            "arm" | "armv7" | "armv7l" => Self::Armv7,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartnerSupport {
    NativeBinary {
        binary_name: String,
        asset_hint: String,
    },
    DockerContainer {
        platform_tag: String,
    },
    Unsupported {
        reason: String,
    },
}

impl PartnerSupport {
    #[allow(dead_code)] // Public fem_core / fem-daemon API
    pub fn is_supported(&self) -> bool {
        !matches!(self, Self::Unsupported { .. })
    }

    #[allow(dead_code)] // Public fem_core / fem-daemon API
    pub fn unsupported_reason(&self) -> Option<&str> {
        match self {
            Self::Unsupported { reason } => Some(reason.as_str()),
            _ => None,
        }
    }
}

#[allow(dead_code)] // Public fem_core / fem-daemon API
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartnerCapabilityRow {
    pub id: String,
    pub os: TargetOs,
    pub arch: TargetArch,
    pub supported: bool,
    pub support: PartnerSupport,
}

/// Known active partner IDs in canonical order.
#[allow(dead_code)] // Public fem_core / fem-daemon API
pub const ALL_PARTNER_IDS: [&str; 10] = [
    "fryvpn",
    "aem",
    "mysterium",
    "diiisco",
    "space_acres",
    "titan",
    "iagon",
    "storj",
    "pawns",
    "sentinel",
];

/// Evaluate partner support for a specific `(integration_id, os, arch)` tuple.
pub fn partner_capability(id: &str, os: TargetOs, arch: TargetArch) -> PartnerSupport {
    match (id, os, arch) {
        // --- Fry dVPN (`frynode` Go binary cross-compiled for all targets) ---
        ("fryvpn", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "frynode.exe".to_string(),
            asset_hint: "frynode-windows-amd64.exe".to_string(),
        },
        ("fryvpn", TargetOs::Linux, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "frynode".to_string(),
            asset_hint: "frynode-linux-amd64".to_string(),
        },
        ("fryvpn", TargetOs::Linux, TargetArch::Aarch64) => PartnerSupport::NativeBinary {
            binary_name: "frynode".to_string(),
            asset_hint: "frynode-linux-arm64".to_string(),
        },
        ("fryvpn", TargetOs::Linux, TargetArch::Armv7) => PartnerSupport::NativeBinary {
            binary_name: "frynode".to_string(),
            asset_hint: "frynode-linux-armv7".to_string(),
        },
        ("fryvpn", TargetOs::MacOs, TargetArch::X86_64 | TargetArch::Aarch64) => {
            PartnerSupport::NativeBinary {
                binary_name: "frynode".to_string(),
                asset_hint: "frynode-darwin".to_string(),
            }
        }

        // --- Olostep (`aem`): upstream only ships Windows Squirrel setup.exe ---
        ("aem", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "OlostepBrowser.exe".to_string(),
            asset_hint: "olostep-setup.exe".to_string(),
        },
        ("aem", _, _) => PartnerSupport::Unsupported {
            reason: "Olostep Browser is currently Windows-only (no upstream Linux/ARM binary \
                     available); gracefully skipped on this platform."
                .to_string(),
        },

        // --- SpaceAcres: Windows desktop GUI installer ---
        ("space_acres", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "space-acres.exe".to_string(),
            asset_hint: "space-acres-windows-x86_64".to_string(),
        },
        ("space_acres", _, _) => PartnerSupport::Unsupported {
            reason: "SpaceAcres desktop farmer is currently Windows-only in Fry Edge Miner; \
                     gracefully skipped on headless Linux/ARM."
                .to_string(),
        },

        // --- MystNodes (`sdk_client`): pinned installer currently ships Windows PE only ---
        ("mysterium", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "sdk_client.exe".to_string(),
            asset_hint: "sdk_client-windows-x86_64.exe".to_string(),
        },
        ("mysterium", _, _) => PartnerSupport::Unsupported {
            reason: "MystNodes: Linux binary packaging pending; Windows-only installer currently."
                .to_string(),
        },

        // --- Titan Network (`titan-edge`): pinned installer currently ships Windows PE/DLLs only ---
        ("titan", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "titan-edge.exe".to_string(),
            asset_hint: "titan-edge-windows-amd64.zip".to_string(),
        },
        ("titan", _, _) => PartnerSupport::Unsupported {
            reason:
                "Titan Network: Linux binary packaging pending; Windows-only installer currently."
                    .to_string(),
        },

        // --- Storj (`storagenode`): installer currently matches storagenode_windows_amd64.zip only ---
        ("storj", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "storagenode.exe".to_string(),
            asset_hint: "storagenode_windows_amd64.zip".to_string(),
        },
        ("storj", _, _) => PartnerSupport::Unsupported {
            reason: "Storj: Linux binary packaging pending; Windows-only installer currently."
                .to_string(),
        },

        // --- Iagon (`iag-cli`): pinned installer currently ships Windows PE only ---
        ("iagon", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::NativeBinary {
            binary_name: "iag-cli-windows.exe".to_string(),
            asset_hint: "iag-cli-windows.exe".to_string(),
        },
        ("iagon", _, _) => PartnerSupport::Unsupported {
            reason:
                "Iagon Storage: Linux binary packaging pending; Windows-only installer currently."
                    .to_string(),
        },

        // --- Docker-managed partners ---
        ("diiisco", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/amd64".to_string(),
        },
        ("diiisco", TargetOs::Linux, TargetArch::X86_64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/amd64".to_string(),
        },
        ("diiisco", TargetOs::Linux, TargetArch::Aarch64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/arm64".to_string(),
        },
        ("diiisco", TargetOs::Linux, TargetArch::Armv7) => PartnerSupport::Unsupported {
            reason: "Diiisco container requires a 64-bit platform (linux/amd64 or linux/arm64)."
                .to_string(),
        },

        ("pawns", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/amd64".to_string(),
        },
        ("pawns", TargetOs::Linux, TargetArch::X86_64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/amd64".to_string(),
        },
        ("pawns", TargetOs::Linux, TargetArch::Aarch64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/arm64".to_string(),
        },
        ("pawns", TargetOs::Linux, TargetArch::Armv7) => PartnerSupport::DockerContainer {
            platform_tag: "linux/arm/v7".to_string(),
        },

        ("sentinel", TargetOs::Windows, TargetArch::X86_64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/amd64".to_string(),
        },
        ("sentinel", TargetOs::Linux, TargetArch::X86_64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/amd64".to_string(),
        },
        ("sentinel", TargetOs::Linux, TargetArch::Aarch64) => PartnerSupport::DockerContainer {
            platform_tag: "linux/arm64".to_string(),
        },
        ("sentinel", TargetOs::Linux, TargetArch::Armv7) => PartnerSupport::Unsupported {
            reason:
                "Sentinel dVPN container requires a 64-bit platform (linux/amd64 or linux/arm64)."
                    .to_string(),
        },

        // --- Fallback ---
        (other_id, other_os, other_arch) => PartnerSupport::Unsupported {
            reason: format!(
                "Integration '{other_id}' is not supported on {other_os:?}/{other_arch:?}."
            ),
        },
    }
}

/// Evaluate partner support for the current compiled host OS & architecture.
pub fn current_host_capability(id: &str) -> PartnerSupport {
    partner_capability(id, TargetOs::current(), TargetArch::current())
}

/// Return `Ok(())` if `id` is supported on the current host, or `Err(reason)` if gated.
pub fn check_host_support(id: &str) -> Result<(), String> {
    match current_host_capability(id) {
        PartnerSupport::Unsupported { reason } => Err(reason),
        _ => Ok(()),
    }
}

/// Full capability table for a target `(os, arch)` (exposed by `fem-daemon` `/api/capabilities`).
#[allow(dead_code)] // Public fem_core / fem-daemon API
pub fn capability_matrix(os: TargetOs, arch: TargetArch) -> Vec<PartnerCapabilityRow> {
    ALL_PARTNER_IDS
        .iter()
        .map(|id| {
            let support = partner_capability(id, os, arch);
            let supported = support.is_supported();
            PartnerCapabilityRow {
                id: (*id).to_string(),
                os,
                arch,
                supported,
                support,
            }
        })
        .collect()
}
