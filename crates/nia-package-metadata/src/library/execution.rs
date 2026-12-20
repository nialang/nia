// SPDX-License-Identifier: GPL-3.0-or-later
//! Target services shared by publication, persisted requirements and queries.
use super::{CompatibilityError, Library, Linkage};
use nia_target::{StackProbe, TargetConfig};
use serde::{Deserialize, Serialize};

/// The final link owns a static provider's probe. A DLL supplies its own.
/// Discriminants are the one-byte tags in the native query domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum StackProbeService {
    None = 0,
    FinalLinkChkstk = 1,
    ImageChkstk = 2,
}

impl StackProbeService {
    fn for_artifact(target: TargetConfig, linkage: Linkage) -> Self {
        match target.stack_probe() {
            None => Self::None,
            Some(StackProbe::WindowsX86_64 | StackProbe::WindowsAarch64) => match linkage {
                Linkage::Static => Self::FinalLinkChkstk,
                Linkage::Shared => Self::ImageChkstk,
                Linkage::Interface => Self::None,
            },
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FinalLinkChkstk => "final_link_chkstk",
            Self::ImageChkstk => "image_chkstk",
        }
    }
}

// Only supported library policies are representable. In particular an
// executable reporter or an implicit heap cannot be requested by an index.
// Zero is reserved for an unspecified policy in these three wire tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
enum Startup {
    Bare = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
enum Trap {
    Direct = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
enum Allocator {
    Explicit = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuntimeServices {
    startup: Startup,
    trap: Trap,
    allocator: Allocator,
    stack_probe: StackProbeService,
}

impl RuntimeServices {
    fn for_artifact(target: TargetConfig, linkage: Linkage) -> Self {
        Self {
            startup: Startup::Bare,
            trap: Trap::Direct,
            allocator: Allocator::Explicit,
            stack_probe: StackProbeService::for_artifact(target, linkage),
        }
    }

    pub(super) fn query_tags(self) -> [u8; 4] {
        [
            self.startup as u8,
            self.trap as u8,
            self.allocator as u8,
            self.stack_probe as u8,
        ]
    }
}

/// Publication fixes the execution environment for a given target. Keep
/// the evidence explicit at persistence and query boundaries. Never use
/// untrusted metadata to choose codegen settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExecutionContract {
    pub(super) cpu: String,
    pub(super) features: u32,
    pub(super) minimum_os: Option<String>,
    pub(super) activation: bool,
    pub(super) services: RuntimeServices,
}

impl ExecutionContract {
    fn baseline(target: TargetConfig, activation: bool, services: RuntimeServices) -> Self {
        Self {
            cpu: target.baseline_cpu().into(),
            features: nia_target::CpuFeatures::baseline(target).bits(),
            minimum_os: target
                .minimum_os_version()
                .map(|version| version.to_string()),
            activation,
            services,
        }
    }

    pub(super) fn validate_index(
        &self,
        target: TargetConfig,
        linkage: Linkage,
    ) -> Result<(), String> {
        self.validate_baseline(target)?;
        let expected = StackProbeService::for_artifact(target, linkage);
        if self.services.stack_probe != expected {
            return Err(format!(
                "library execution contract stack_probe mismatch for {target} {linkage:?} (expected {}, found {})",
                expected.label(),
                self.services.stack_probe.label()
            ));
        }
        Ok(())
    }

    /// A saved requirement records a native obligation. The actual candidate
    /// is selected later, so accept either role supported by this target.
    pub(super) fn validate_requirement(&self, target: TargetConfig) -> Result<(), String> {
        self.validate_baseline(target)?;
        if ![Linkage::Static, Linkage::Shared]
            .into_iter()
            .any(|linkage| {
                StackProbeService::for_artifact(target, linkage) == self.services.stack_probe
            })
        {
            return Err(format!(
                "invalid execution contract stack_probe {} for {target}",
                self.services.stack_probe.label()
            ));
        }
        Ok(())
    }

    fn validate_baseline(&self, target: TargetConfig) -> Result<(), String> {
        let expected = Self::baseline(target, self.activation, self.services);
        let field = if self.cpu != expected.cpu {
            "CPU"
        } else if self.features != expected.features {
            "CPU features"
        } else if self.minimum_os != expected.minimum_os {
            "minimum OS"
        } else {
            return Ok(());
        };
        Err(format!(
            "library execution contract {field} mismatch for {target}"
        ))
    }

    pub(super) fn check_provider(&self, library: &Library) -> Result<(), CompatibilityError> {
        let provided = library.services().stack_probe;
        if self.services.stack_probe != provided {
            return Err(CompatibilityError::StackProbe {
                required: self.services.stack_probe,
                provided,
            });
        }
        if self.activation != library.activation {
            return Err(CompatibilityError::Activation);
        }
        Ok(())
    }
}

impl Library {
    fn services(&self) -> RuntimeServices {
        RuntimeServices::for_artifact(self.target, self.linkage)
    }

    pub(super) fn execution(&self) -> ExecutionContract {
        ExecutionContract::baseline(self.target, self.activation, self.services())
    }

    /// Retain a local definition only when this image owns the service.
    pub fn image_stack_probe(&self) -> Option<StackProbe> {
        if self.services().stack_probe == StackProbeService::ImageChkstk {
            self.target.stack_probe()
        } else {
            None
        }
    }
}
