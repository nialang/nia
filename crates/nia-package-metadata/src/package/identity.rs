use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackageId {
    pub namespace: String,
    pub name: String,
    pub version: PackageVersion,
}

/// A parsed SemVer package release. Build metadata remains part of package
/// identity even though SemVer precedence ignores it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackageVersion {
    parsed: Version,
    text: String,
}

/// A parsed SemVer requirement for selecting a package release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageVersionRequirement(semver::VersionReq);

impl PackageVersionRequirement {
    /// Parses a standard SemVer requirement expression.
    pub fn parse(value: &str) -> Result<Self, semver::Error> {
        let trimmed = value.trim_start();
        if trimmed
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_digit())
            && !trimmed.contains(['*', 'x', 'X'])
        {
            // semver accepts a bare partial version as an implicit caret
            // requirement. Nia requires callers to choose that policy
            // explicitly, so preserve the parser's error type while rejecting
            // the shorthand at the metadata boundary.
            return Err(semver::VersionReq::parse("?").expect_err("invalid requirement"));
        }
        semver::VersionReq::parse(value).map(Self)
    }

    /// Returns whether the requirement admits a package version.
    pub fn matches(&self, version: &PackageVersion) -> bool {
        self.0.matches(&version.parsed)
    }
}

impl FromStr for PackageVersionRequirement {
    type Err = semver::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl fmt::Display for PackageVersionRequirement {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Registry package name used as the key for single-version resolution.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RegistryPackageName {
    pub namespace: String,
    pub name: String,
}

/// One registry constraint and the dependency path that introduced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryVersionConstraint {
    pub package: RegistryPackageName,
    pub requirement: PackageVersionRequirement,
    pub requiring_package: PackageId,
    pub dependency_chain: Vec<String>,
}

/// Selects one version per registry package from a complete candidate set.
/// Stable releases are preferred; prereleases are considered only when no
/// stable candidate satisfies every constraint.
pub fn solve_registry_versions(
    constraints: &[RegistryVersionConstraint],
    candidates: &[PackageId],
) -> io::Result<BTreeMap<RegistryPackageName, PackageId>> {
    let mut grouped = BTreeMap::<RegistryPackageName, Vec<&RegistryVersionConstraint>>::new();
    for constraint in constraints {
        grouped
            .entry(constraint.package.clone())
            .or_default()
            .push(constraint);
    }

    let mut selected = BTreeMap::new();
    for (package, package_constraints) in grouped {
        let matches_all = |candidate: &&PackageId| {
            candidate.namespace == package.namespace
                && candidate.name == package.name
                && package_constraints
                    .iter()
                    .all(|constraint| constraint.requirement.matches(&candidate.version))
        };
        let stable = candidates
            .iter()
            .filter(matches_all)
            .filter(|candidate| candidate.version.parsed.pre.is_empty())
            .max_by(|left, right| {
                left.version
                    .parsed
                    .cmp_precedence(&right.version.parsed)
                    .then_with(|| left.version.as_str().cmp(right.version.as_str()))
            });
        let prerelease = || {
            candidates.iter().filter(matches_all).max_by(|left, right| {
                left.version
                    .parsed
                    .cmp_precedence(&right.version.parsed)
                    .then_with(|| left.version.as_str().cmp(right.version.as_str()))
            })
        };
        if let Some(candidate) = stable.or_else(prerelease) {
            selected.insert(package, candidate.clone());
        } else {
            let mut details = package_constraints
                .iter()
                .map(|constraint| {
                    let chain = if constraint.dependency_chain.is_empty() {
                        constraint.requiring_package.canonical_text()
                    } else {
                        constraint.dependency_chain.join(" -> ")
                    };
                    format!(
                        "{} requires {} ({})",
                        constraint.requiring_package.canonical_text(),
                        constraint.requirement,
                        chain
                    )
                })
                .collect::<Vec<_>>();
            details.sort();
            details.dedup();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "no single version of {}/{} satisfies all registry constraints: {}",
                    package.namespace,
                    package.name,
                    details.join("; ")
                ),
            ));
        }
    }
    Ok(selected)
}

impl PackageVersion {
    /// Parses a strict SemVer 2.0.0 release.
    pub fn parse(value: &str) -> Result<Self, semver::Error> {
        let parsed = Version::parse(value)?;
        Ok(Self {
            parsed,
            text: value.to_owned(),
        })
    }

    /// Returns the canonical SemVer text used in manifests and metadata.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl FromStr for PackageVersion {
    type Err = semver::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl fmt::Display for PackageVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl Ord for PackageVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parsed
            .cmp(&other.parsed)
            .then_with(|| self.text.cmp(&other.text))
    }
}

impl PartialOrd for PackageVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PackageId {
    /// Returns the canonical text used at compiler identity boundaries.
    pub fn canonical_text(&self) -> String {
        format!(
            "{}/{}@{}",
            canonical_component(&self.namespace),
            canonical_component(&self.name),
            canonical_component(self.version.as_str())
        )
    }

    /// Returns the canonical identity of a package shipped with the toolchain.
    ///
    /// The protocol epoch is part of the version, so linkage owned by one
    /// release line never matches another.
    pub fn toolchain(name: &str) -> Self {
        Self {
            namespace: "nia".into(),
            name: name.into(),
            version: PackageVersion::parse(&format!(
                "{COMPILER_VERSION}+{name}{}",
                NIA_PROTOCOL_EPOCH
            ))
            .expect("toolchain package identity is valid SemVer"),
        }
    }
}

pub(super) fn canonical_component(value: &str) -> String {
    let mut canonical = String::with_capacity(value.len());
    for byte in value.bytes() {
        if matches!(byte, b'%' | b'/' | b'@' | 0..=0x1f | 0x7f..=0xff) {
            use std::fmt::Write as _;
            write!(canonical, "%{byte:02X}").expect("writing to a string cannot fail");
        } else {
            canonical.push(char::from(byte));
        }
    }
    canonical
}
