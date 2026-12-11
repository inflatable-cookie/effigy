use std::fmt;
use std::str::FromStr;

use barge::run::{PlatformConstraint, PlatformRequirement};

/// A validated platform requirement as declared by a manifest.
///
/// Barge parses the full requirement, while its `Display` implementation is
/// currently on `PlatformConstraint`. This wrapper keeps need suffixes when
/// formatting the canonical platform constraint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManifestTaskPlatform(PlatformRequirement);

impl ManifestTaskPlatform {
    /// Parse a platform requirement with optional Barge capability needs.
    pub fn parse(value: &str) -> Result<Self, barge::Error> {
        PlatformRequirement::parse(value).map(Self)
    }

    /// Whether the requirement selects local execution.
    pub fn is_local(&self) -> bool {
        self.0.platform == PlatformConstraint::Local
    }

    /// Whether the requirement is the portable `any` platform with no
    /// capability needs, no remote pin and no image profile: any host that
    /// can run Effigy at all can run it locally.
    pub fn is_portable_any(&self) -> bool {
        self.0.platform == PlatformConstraint::Any
            && self.0.needs == barge::run::Capabilities::default()
            && !self.0.remote
            && self.0.image.is_none()
    }
}

impl FromStr for ManifestTaskPlatform {
    type Err = barge::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl fmt::Display for ManifestTaskPlatform {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let needs = &self.0.needs;
        write!(formatter, "{}", self.0.platform)?;
        if needs.display {
            formatter.write_str("+display")?;
        }
        if needs.gpu {
            formatter.write_str("+gpu")?;
        }
        if self.0.remote {
            formatter.write_str("+remote")?;
        }
        if let Some(cores) = needs.min_cores {
            write!(formatter, "+cores={cores}")?;
        }
        if let Some(bytes) = needs.min_memory_bytes {
            write!(formatter, "+memory={}", format_size(bytes))?;
        }
        if let Some(bytes) = needs.min_vram_bytes {
            write!(formatter, "+vram={}", format_size(bytes))?;
        }
        for label in &needs.labels {
            write!(formatter, "+label={label}")?;
        }
        Ok(())
    }
}

fn format_size(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    if bytes.is_multiple_of(GIB) {
        format!("{}g", bytes / GIB)
    } else {
        format!("{}m", bytes / MIB)
    }
}

#[cfg(test)]
mod tests {
    use super::ManifestTaskPlatform;

    #[test]
    fn platform_requirements_parse_and_format_need_suffixes() {
        let host = format!(
            "{}-{}+cores=8+memory=16g",
            if cfg!(target_os = "macos") {
                "darwin"
            } else {
                std::env::consts::OS
            },
            std::env::consts::ARCH
        );
        for (input, expected) in [
            ("any+display", "any+display".to_owned()),
            ("linux-x86_64+gpu", "linux-x86_64+gpu".to_owned()),
            ("host+cores=8+memory=16g", host),
            ("linux+label=oxide", "linux-any+label=oxide".to_owned()),
            (
                "any+label=oxide+display+vram=512m+gpu",
                "any+display+gpu+vram=512m+label=oxide".to_owned(),
            ),
        ] {
            let platform = ManifestTaskPlatform::parse(input).expect("valid platform requirement");
            assert_eq!(platform.to_string(), expected, "{input}");
        }
    }

    #[test]
    fn only_bare_any_is_portable_back_to_any_host() {
        for value in ["any", "any-any"] {
            let platform = ManifestTaskPlatform::parse(value).expect("valid platform");
            assert!(platform.is_portable_any(), "{value}");
        }
        for value in [
            "any+gpu",
            "any+display",
            "any+remote",
            "any+cores=8",
            "any+label=oxide",
            "any-aarch64",
            "linux-x86_64",
            "local",
        ] {
            let platform = ManifestTaskPlatform::parse(value).expect("valid platform");
            assert!(!platform.is_portable_any(), "{value}");
        }
    }

    #[test]
    fn platform_requirements_reject_invalid_need_suffixes() {
        for input in [
            "any+dispaly",
            "linux+gpu=1",
            "host+cores=0",
            "any+memory=16",
            "linux+label=has space",
            "any+gpu+gpu",
        ] {
            assert!(ManifestTaskPlatform::parse(input).is_err(), "{input}");
        }
    }
}
