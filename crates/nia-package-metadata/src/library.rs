// SPDX-License-Identifier: GPL-3.0-or-later
//! Closed, relocatable native library interfaces. Only compiler-owned
//! spellings reach generated bindings. No paths are accepted from metadata.
use nia_compat::formats::LIBRARY_INTERFACE;
use nia_target::{Os, TargetConfig};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_RECORD: usize = 256 * 1024;
const MAX_EXPORTS: usize = 256;
static REQUIREMENTS_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub mod query;
pub mod template;
use template::Template;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub publisher: String,
    pub name: String,
    pub series: String,
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub templates: Vec<String>,
    pub linkage: Linkage,
}

/// Native delivery policy. Both modes use the same semantic interface.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Linkage {
    Interface,
    Static,
    Shared,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Interface {
    pub publisher: String,
    pub name: String,
    pub series: String,
    pub exports: Vec<Export>,
    #[serde(default)]
    pub templates: Vec<Template>,
    #[serde(default)]
    pub traits: Vec<template::Trait>,
}

/// The part of a library contract that an already-built client actually
/// consumed.  A requirements record deliberately contains only the selected
/// roots.  An unrelated export can therefore be added without invalidating a
/// client that never referenced it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClientRequirements {
    pub publisher: String,
    pub name: String,
    pub series: String,
    pub epoch: u32,
    pub target: String,
    pub exports: Vec<Export>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatibilityError {
    Identity,
    MissingExport(String),
    ContractChanged {
        name: String,
        difference: ContractDifference,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractDifference {
    Parameters,
    Result,
    NominalDefinitions,
}

impl ClientRequirements {
    const MAX_BYTES: usize = MAX_RECORD;

    /// Encode a bounded, integrity-checked requirements record for storage
    /// beside a client build.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let payload = toml::to_string(self).map_err(|error| error.to_string())?;
        if payload.len() > Self::MAX_BYTES {
            return Err("library requirements exceed size limit".into());
        }
        let mut bytes = nia_compat::formats::LIBRARY_REQUIREMENTS.magic.to_vec();
        bytes.extend_from_slice(blake3::hash(payload.as_bytes()).as_bytes());
        bytes.extend_from_slice(payload.as_bytes());
        Ok(bytes)
    }

    /// Write a requirements record to a build-owned sidecar path.
    ///
    /// The caller chooses the path because a client may keep several
    /// requirement snapshots for different target or linkage plans. The
    /// encoded bytes are complete before the file is replaced, so a failed
    /// serialization never publishes a partial record.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let bytes = self.encode()?;
        let file_name = path
            .file_name()
            .ok_or("requirements path has no file name")?;
        let mut temporary_name = file_name.to_os_string();
        temporary_name.push(format!(
            ".tmp-{}-{}",
            std::process::id(),
            REQUIREMENTS_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = path.with_file_name(temporary_name);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| {
                format!(
                    "cannot create library requirements {}: {error}",
                    temporary.display()
                )
            })?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| {
                let _ = fs::remove_file(&temporary);
                format!(
                    "cannot write library requirements {}: {error}",
                    temporary.display()
                )
            })?;
        drop(file);
        if let Err(error) = replace_requirements_file(&temporary, path) {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "cannot publish library requirements {}: {error}",
                path.display()
            ));
        }
        Ok(())
    }

    /// Remove a previously published sidecar after a successful rebuild that
    /// no longer has a native library dependency.
    pub fn remove(path: &Path) -> Result<(), String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "cannot remove library requirements {}: {error}",
                path.display()
            )),
        }
    }

    /// Read and validate a requirements sidecar emitted by [`Self::write`].
    pub fn read(path: &Path, target: TargetConfig) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|error| {
            format!(
                "cannot read library requirements {}: {error}",
                path.display()
            )
        })?;
        Self::decode(&bytes, target)
    }

    /// Decode and validate a requirements record without trusting its roots.
    pub fn decode(bytes: &[u8], target: TargetConfig) -> Result<Self, String> {
        let header = nia_compat::formats::LIBRARY_REQUIREMENTS.magic.len() + 32;
        let (prefix, payload) = bytes
            .split_at_checked(header)
            .ok_or("truncated library requirements")?;
        if payload.len() > Self::MAX_BYTES
            || prefix[..8] != *nia_compat::formats::LIBRARY_REQUIREMENTS.magic
            || prefix[8..] != *blake3::hash(payload).as_bytes()
        {
            return Err("library requirements integrity check failed".into());
        }
        let requirements: Self =
            toml::from_str(std::str::from_utf8(payload).map_err(|error| error.to_string())?)
                .map_err(|error| format!("invalid library requirements: {error}"))?;
        requirements.validate()?;
        if requirements.target != target.name() {
            return Err("library requirements target mismatch".into());
        }
        Ok(requirements)
    }

    fn validate(&self) -> Result<(), String> {
        if self.epoch != nia_compat::PROTOCOL_EPOCH
            || ![&self.publisher, &self.name, &self.series]
                .into_iter()
                .all(|value| identifier(value))
            || self.exports.is_empty()
            || self
                .exports
                .windows(2)
                .any(|pair| pair[0].name >= pair[1].name)
        {
            return Err("invalid library requirements identity or roots".into());
        }
        let target = TargetConfig::parse(&self.target)
            .map_err(|error| format!("invalid library requirements target: {error}"))?;
        Interface {
            publisher: self.publisher.clone(),
            name: self.name.clone(),
            series: self.series.clone(),
            exports: self.exports.clone(),
            templates: vec![],
            traits: vec![],
        }
        .validate(target)
    }
}

#[cfg(not(windows))]
fn replace_requirements_file(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    fs::rename(temporary, destination)
}

#[cfg(windows)]
fn replace_requirements_file(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let temporary = temporary
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    // SAFETY: both paths are NUL-terminated buffers that remain alive for the
    // duration of the call. The operation replaces one file in place.
    let result = unsafe {
        MoveFileExW(
            temporary.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Export {
    pub name: String,
    pub parameters: Vec<Value>,
    pub result: Value,
}

/// Prefix order keeps decoding independent of the host call stack. Arity
/// determines each subtree, so no session-local type IDs cross the boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValuePart {
    Scalar { ty: Scalar },
    Vector { elem: Scalar, lanes: u32 },
    Tuple { fields: u32 },
    Array { length: u64 },
    Record { name: String, fields: Vec<String> },
    Optional,
    Callback { parameters: u32 },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Value {
    parts: Vec<ValuePart>,
    #[serde(skip)]
    spelling: String,
    #[serde(skip)]
    records: BTreeMap<String, String>,
}

pub const MAX_VALUE_PARTS: usize = 256;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scalar {
    Bool,
    Char,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    I128,
    U128,
    Isize,
    Usize,
    F32,
    F64,
}

impl Scalar {
    fn spelling(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Char => "char",
            Self::I8 => "i8",
            Self::U8 => "u8",
            Self::I16 => "i16",
            Self::U16 => "u16",
            Self::I32 => "i32",
            Self::U32 => "u32",
            Self::I64 => "i64",
            Self::U64 => "u64",
            Self::I128 => "i128",
            Self::U128 => "u128",
            Self::Isize => "isize",
            Self::Usize => "usize",
            Self::F32 => "f32",
            Self::F64 => "f64",
        }
    }
}

impl Value {
    pub fn spelling(&self) -> &str {
        &self.spelling
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(Vec::<ValuePart>::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
}

impl TryFrom<Vec<ValuePart>> for Value {
    type Error = String;

    fn try_from(parts: Vec<ValuePart>) -> Result<Self, String> {
        if parts.len() > MAX_VALUE_PARTS {
            return Err("library value exceeds type size limit".into());
        }
        let mut records = BTreeMap::new();
        let mut stack: Vec<(String, usize)> = Vec::new();
        for part in parts.iter().rev() {
            let mut depth = 0;
            let mut child = || {
                let (text, nested) = stack.pop().ok_or("missing library type operand")?;
                depth = depth.max(nested);
                Ok::<_, String>(text)
            };
            let text = match *part {
                ValuePart::Scalar { ty } => ty.spelling().to_owned(),
                ValuePart::Vector { elem, lanes } if elem != Scalar::Char && lanes != 0 => {
                    format!("{}x{lanes}", elem.spelling())
                }
                ValuePart::Tuple { fields } if fields != 1 && fields <= 64 => {
                    let fields = (0..fields)
                        .map(|_| child())
                        .collect::<Result<Vec<_>, _>>()?;
                    format!("({})", fields.join(", "))
                }
                ValuePart::Array { length } => format!("[{}; {length}]", child()?),
                ValuePart::Record {
                    ref name,
                    ref fields,
                } => {
                    if !identifier(name)
                        || name == "niaProvider"
                        || reserved_binding_name(name)
                        || fields.len() > 64
                    {
                        return Err("invalid library record name or field count".into());
                    }
                    let mut seen = BTreeSet::new();
                    let mut members = Vec::with_capacity(fields.len());
                    for field in fields {
                        if !identifier(field) || !seen.insert(field) {
                            return Err(format!("invalid or duplicate field in {name}"));
                        }
                        members.push(format!("{field}: {}", child()?));
                    }
                    let body = members.join(", ");
                    if records.get(name).is_some_and(|previous| previous != &body) {
                        return Err(format!("conflicting definitions of {name}"));
                    }
                    records.insert(name.clone(), body);
                    name.clone()
                }
                ValuePart::Optional => format!("?{}", child()?),
                ValuePart::Callback { parameters } if parameters <= 64 => {
                    let args = (0..parameters)
                        .map(|_| child())
                        .collect::<Result<Vec<_>, _>>()?;
                    format!("&fun({}) {}", args.join(", "), child()?)
                }
                _ => return Err("invalid library type shape".into()),
            };
            if depth >= 32 {
                return Err("library value exceeds type nesting limit".into());
            }
            stack.push((text, depth + 1));
        }
        if stack.len() != 1 {
            return Err("expected one complete library value".into());
        }
        let (spelling, _) = stack.pop().unwrap();
        Ok(Self {
            parts,
            spelling,
            records,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    epoch: u32,
    compiler: String,
    target: String,
    interface: Interface,
    artifacts: ArtifactDigests,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ArtifactDigests {
    Interface,
    Static {
        archive: String,
    },
    Shared {
        image: String,
        imports: Option<String>,
    },
}

impl ArtifactDigests {
    fn linkage(&self) -> Linkage {
        match self {
            Self::Interface => Linkage::Interface,
            Self::Static { .. } => Linkage::Static,
            Self::Shared { .. } => Linkage::Shared,
        }
    }

    fn validate(&self, target: TargetConfig) -> Result<(), String> {
        let valid = |hash: &str| blake3::Hash::from_hex(hash).is_ok();
        let valid = match self {
            Self::Interface => true,
            Self::Static { archive } => valid(archive),
            Self::Shared { image, imports } => {
                valid(image)
                    && imports.is_some() == (target.os() == Os::Windows)
                    && imports.as_deref().is_none_or(valid)
            }
        };
        if valid {
            Ok(())
        } else {
            Err("invalid library artifact digests".into())
        }
    }
}

pub enum ArtifactPaths {
    Interface,
    Static {
        archive: PathBuf,
    },
    Shared {
        image: PathBuf,
        imports: Option<PathBuf>,
    },
}

impl ArtifactPaths {
    fn digests(&self) -> Result<ArtifactDigests, String> {
        Ok(match self {
            Self::Interface => ArtifactDigests::Interface,
            Self::Static { archive } => ArtifactDigests::Static {
                archive: digest(archive)?,
            },
            Self::Shared { image, imports } => ArtifactDigests::Shared {
                image: digest(image)?,
                imports: imports.as_deref().map(digest).transpose()?,
            },
        })
    }
}

#[derive(Debug)]
pub struct Library {
    pub interface: Interface,
    pub target: TargetConfig,
    linkage: Linkage,
    compiler: String,
}

/// A checked interface can be consumed before native artifacts are installed.
#[derive(Debug)]
pub struct Import {
    pub library: Library,
    artifacts: ArtifactDigests,
}

pub enum NativeLinkInput {
    Interface,
    Archive(PathBuf),
    Shared(PathBuf),
}

impl Import {
    /// Open a replacement and validate it against an already-built client's
    /// recorded roots before any native artifact is selected.
    pub fn open_for_requirements(
        path: &Path,
        target: TargetConfig,
        requirements: &ClientRequirements,
    ) -> Result<Self, String> {
        let import = Library::open(path, target)?;
        import
            .library
            .check_requirements(requirements)
            .map_err(|error| match error {
                CompatibilityError::Identity => "library identity or target changed".into(),
                CompatibilityError::MissingExport(name) => {
                    format!("required library export is missing: {name}")
                }
                CompatibilityError::ContractChanged { name, difference } => {
                    format!(
                        "required library export contract changed: {name} ({})",
                        difference.label()
                    )
                }
            })?;
        Ok(import)
    }

    /// Open a replacement using a previously persisted client requirements
    /// sidecar. The sidecar is decoded before the replacement is accepted.
    pub fn open_for_requirements_file(
        index: &Path,
        target: TargetConfig,
        requirements: &Path,
    ) -> Result<Self, String> {
        let requirements = ClientRequirements::read(requirements, target)?;
        Self::open_for_requirements(index, target, &requirements)
    }

    pub fn verified_link_input(&self, root: &Path) -> Result<NativeLinkInput, String> {
        let paths = self.library.artifact_paths(root);
        if paths.digests()? != self.artifacts {
            return Err(format!(
                "library content mismatch: {}",
                self.library.identity()
            ));
        }
        Ok(match paths {
            ArtifactPaths::Interface => NativeLinkInput::Interface,
            ArtifactPaths::Static { archive } => NativeLinkInput::Archive(archive),
            ArtifactPaths::Shared { image, imports } => {
                NativeLinkInput::Shared(imports.unwrap_or(image))
            }
        })
    }
}

fn read(path: &Path) -> Result<String, String> {
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|f| f.take(MAX_RECORD as u64 + 1).read_to_string(&mut text))
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if text.len() > MAX_RECORD {
        return Err("library record exceeds size limit".into());
    }
    Ok(text)
}

fn digest(path: &Path) -> Result<String, String> {
    let mut hash = blake3::Hasher::new();
    let mut input =
        fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    hash.update_reader(&mut input).map_err(|e| e.to_string())?;
    Ok(hash.finalize().to_hex().to_string())
}

fn identifier(s: &str) -> bool {
    s.len() <= 64
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn reserved_binding_name(name: &str) -> bool {
    name == "isCompatible" || name.starts_with("nia_query_")
}

impl Export {
    fn records(&self) -> impl Iterator<Item = (&str, &str)> {
        self.parameters
            .iter()
            .chain([&self.result])
            .flat_map(|value| &value.records)
            .map(|(name, fields)| (name.as_str(), fields.as_str()))
    }
}

impl ContractDifference {
    fn label(self) -> &'static str {
        match self {
            Self::Parameters => "parameters",
            Self::Result => "result",
            Self::NominalDefinitions => "nominal definitions",
        }
    }
}

impl Interface {
    /// One definition per nominal identity in this library series.
    pub fn records(&self) -> Result<BTreeMap<&str, &str>, String> {
        let mut records = BTreeMap::new();
        for (name, body) in self.exports.iter().flat_map(Export::records) {
            if records.insert(name, body).is_some_and(|old| old != body) {
                return Err(format!("conflicting definitions of {name}"));
            }
        }
        Ok(records)
    }

    fn validate(&self, target: TargetConfig) -> Result<(), String> {
        if ![&self.publisher, &self.name, &self.series]
            .into_iter()
            .all(|s| identifier(s))
            || !(1..=MAX_EXPORTS).contains(&(self.exports.len() + self.templates.len()))
        {
            return Err("invalid library identity or export count".into());
        }
        let records = self.records()?;
        let mut seen = BTreeSet::new();
        for name in self.templates.iter().filter_map(|t| t.name.as_ref()) {
            if records.contains_key(name.as_str()) || !seen.insert(name) {
                return Err(format!("invalid or duplicate template {name}"));
            }
        }
        for declaration in &self.traits {
            if records.contains_key(declaration.name.as_str()) || !seen.insert(&declaration.name) {
                return Err(format!("conflicting template trait {}", declaration.name));
            }
        }
        template::bindings(&self.templates, &self.traits, target)?;
        for export in &self.exports {
            if !identifier(&export.name)
                || reserved_binding_name(&export.name)
                || !seen.insert(&export.name)
            {
                return Err(format!(
                    "invalid, reserved or duplicate library export {}",
                    export.name
                ));
            }
            if export.parameters.len() > 64 {
                return Err(format!("unsupported arity in {}", export.name));
            }
        }
        Ok(())
    }
}

impl Library {
    pub fn linkage(&self) -> Linkage {
        self.linkage
    }

    fn new(
        mut interface: Interface,
        target: TargetConfig,
        linkage: Linkage,
    ) -> Result<Self, String> {
        interface.validate(target)?;
        if interface.exports.is_empty() != (linkage == Linkage::Interface) {
            return Err("interface linkage requires only templates, native linkage requires at least one export".into());
        }
        // Template calls use table indices. The producer orders roots before assigning slots.
        // Export selection order must not affect binding source or slot numbering.
        interface.exports.sort_by(|a, b| a.name.cmp(&b.name));
        let compiler = digest(&std::env::current_exe().map_err(|e| e.to_string())?)?;
        Ok(Self {
            interface,
            target,
            linkage,
            compiler,
        })
    }

    pub fn declaration(
        path: &Path,
        target: TargetConfig,
        resolve: impl FnOnce(&Selection) -> Result<Interface, String>,
    ) -> Result<Self, String> {
        let selection: Selection = toml::from_str(&read(path)?)
            .map_err(|e| format!("invalid library declaration: {e}"))?;
        if !(1..=MAX_EXPORTS).contains(&(selection.exports.len() + selection.templates.len())) {
            return Err("invalid library export count".into());
        }
        Self::new(resolve(&selection)?, target, selection.linkage)
    }

    pub fn identity(&self) -> String {
        let i = &self.interface;
        format!(
            "{}.{}.{}.{}",
            i.publisher,
            i.name,
            i.series,
            nia_compat::PROTOCOL_EPOCH
        )
    }

    pub fn symbol(&self) -> String {
        format!(
            "nia_query_table_{}",
            blake3::hash(self.identity().as_bytes()).to_hex()
        )
    }

    /// Capture the exact public roots used by a client.
    pub fn requirements(&self, roots: &[&str]) -> Result<ClientRequirements, String> {
        let mut exports = Vec::with_capacity(roots.len());
        for &name in roots {
            let export = self
                .interface
                .exports
                .iter()
                .find(|export| export.name == name)
                .ok_or_else(|| format!("unknown library export {name}"))?;
            exports.push(export.clone());
        }
        exports.sort_by(|left, right| left.name.cmp(&right.name));
        if exports.windows(2).any(|pair| pair[0].name == pair[1].name) {
            return Err("duplicate library requirement root".into());
        }
        Ok(ClientRequirements {
            publisher: self.interface.publisher.clone(),
            name: self.interface.name.clone(),
            series: self.interface.series.clone(),
            epoch: nia_compat::PROTOCOL_EPOCH,
            target: self.target.name(),
            exports,
        })
    }

    /// Check a replacement against the roots recorded by an old client.
    ///
    /// This is intentionally scoped to the currently published closed-export
    /// contract.  It does not infer effects or callback refinements from a
    /// native symbol.  Those facts must be added to the requirements format
    /// before they can participate in compatibility decisions.
    pub fn check_requirements(
        &self,
        requirements: &ClientRequirements,
    ) -> Result<(), CompatibilityError> {
        if requirements.publisher != self.interface.publisher
            || requirements.name != self.interface.name
            || requirements.series != self.interface.series
            || requirements.epoch != nia_compat::PROTOCOL_EPOCH
            || requirements.target != self.target.name()
        {
            return Err(CompatibilityError::Identity);
        }
        for required in &requirements.exports {
            let Some(provided) = self
                .interface
                .exports
                .iter()
                .find(|export| export.name == required.name)
            else {
                return Err(CompatibilityError::MissingExport(required.name.clone()));
            };
            let provided_parts = self.contract_parts(provided);
            let required_parts = self.contract_parts(required);
            let difference = if provided_parts.0 != required_parts.0 {
                ContractDifference::Parameters
            } else if provided_parts.1 != required_parts.1 {
                ContractDifference::Result
            } else {
                ContractDifference::NominalDefinitions
            };
            if provided_parts != required_parts {
                return Err(CompatibilityError::ContractChanged {
                    name: required.name.clone(),
                    difference,
                });
            }
        }
        Ok(())
    }

    fn contract_parts(&self, export: &Export) -> (String, String, String) {
        let args = export
            .parameters
            .iter()
            .map(Value::spelling)
            .collect::<Vec<_>>()
            .join(",");
        // Bind only the nominal closure of this entry. Adding an unrelated
        // record must leave existing clients compatible.
        let mut definitions = String::new();
        for (name, body) in export.records().collect::<BTreeMap<_, _>>() {
            definitions.push_str(&format!("|{name}{{{body}}}"));
        }
        (args, export.result.spelling().to_owned(), definitions)
    }

    fn contract(&self, export: &Export) -> String {
        let (parameters, result, definitions) = self.contract_parts(export);
        format!("({parameters})->{result}{definitions}")
    }

    pub fn artifact_paths(&self, root: &Path) -> ArtifactPaths {
        let name = self.symbol();
        match self.linkage {
            Linkage::Interface => ArtifactPaths::Interface,
            Linkage::Static => ArtifactPaths::Static {
                archive: root.join(format!("lib{name}.a")),
            },
            Linkage::Shared => match self.target.os() {
                Os::Windows => ArtifactPaths::Shared {
                    image: root.join(format!("{name}.dll")),
                    imports: Some(root.join(format!("{name}.lib"))),
                },
                Os::Linux => ArtifactPaths::Shared {
                    image: root.join(format!("lib{name}.so")),
                    imports: None,
                },
                Os::Macos => ArtifactPaths::Shared {
                    image: root.join(format!("lib{name}.dylib")),
                    imports: None,
                },
            },
        }
    }

    /// Write the index last in an unpublished staging directory.
    pub fn seal(self, root: &Path) -> Result<(), String> {
        let artifacts = self.artifact_paths(root).digests()?;
        let manifest = Manifest {
            epoch: nia_compat::PROTOCOL_EPOCH,
            compiler: self.compiler,
            target: self.target.name(),
            interface: self.interface,
            artifacts,
        };
        let text = toml::to_string(&manifest).map_err(|e| e.to_string())?;
        if text.len() > MAX_RECORD {
            return Err("library record exceeds size limit".into());
        }
        let mut bytes = LIBRARY_INTERFACE.magic.to_vec();
        bytes.extend_from_slice(blake3::hash(text.as_bytes()).as_bytes());
        bytes.extend_from_slice(text.as_bytes());
        fs::write(root.join("interface.nialib"), bytes).map_err(|e| e.to_string())
    }

    pub fn open(path: &Path, target: TargetConfig) -> Result<Import, String> {
        let mut bytes = Vec::new();
        fs::File::open(path)
            .and_then(|file| file.take(MAX_RECORD as u64 + 41).read_to_end(&mut bytes))
            .map_err(|e| e.to_string())?;
        let (header, payload) = bytes
            .split_at_checked(40)
            .ok_or("truncated library index")?;
        if payload.len() > MAX_RECORD
            || &header[..8] != LIBRARY_INTERFACE.magic
            || &header[8..] != blake3::hash(payload).as_bytes()
        {
            return Err("library index integrity check failed".into());
        }
        let m: Manifest = toml::from_str(std::str::from_utf8(payload).map_err(|e| e.to_string())?)
            .map_err(|e| format!("invalid library index: {e}"))?;
        if m.epoch != nia_compat::PROTOCOL_EPOCH || m.target != target.name() {
            return Err(format!(
                "incompatible library epoch or target: {} {}",
                m.epoch, m.target
            ));
        }
        m.artifacts.validate(target)?;
        let lib = Self::new(m.interface, target, m.artifacts.linkage())?;
        if lib.compiler != m.compiler {
            return Err("library requires the producing compiler build".into());
        }
        Ok(Import {
            library: lib,
            artifacts: m.artifacts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn value_records_require_one_bounded_complete_type() {
        use ValuePart::*;
        let int = || ValuePart::Scalar {
            ty: super::Scalar::I32,
        };
        let pair = Tuple { fields: 2 };
        let callback = Callback { parameters: 1 };
        for parts in [
            vec![],
            vec![int(), int()],
            vec![pair.clone(), int()],
            vec![callback.clone(), int()],
            vec![Tuple { fields: 1 }, int()],
            vec![Optional; 40],
            vec![Vector {
                elem: super::Scalar::U8,
                lanes: 0,
            }],
            vec![Array { length: 3 }],
            vec![int(); MAX_VALUE_PARTS + 1],
        ] {
            assert!(Value::try_from(parts).is_err());
        }
        let mut deep = vec![Optional; 32];
        deep.push(int());
        assert!(Value::try_from(deep).is_err());
        let value = Value::try_from(vec![
            callback,
            pair,
            int(),
            int(),
            Optional,
            Array { length: 3 },
            int(),
        ])
        .unwrap();
        assert_eq!(value.spelling(), "&fun((i32, i32)) ?[i32; 3]");
    }

    #[test]
    fn field_renames_change_only_contracts_that_use_the_record() {
        let contracts = |field: &str| {
            let int = ValuePart::Scalar { ty: Scalar::I32 };
            let point = Value::try_from(vec![
                ValuePart::Record {
                    name: "Point".into(),
                    fields: vec![field.into()],
                },
                int.clone(),
            ])
            .unwrap();
            let library = Library {
                interface: Interface {
                    publisher: "example".into(),
                    name: "geometry".into(),
                    series: "stable".into(),
                    templates: vec![],
                    traits: vec![],
                    exports: vec![
                        Export {
                            name: "make".into(),
                            parameters: vec![],
                            result: point,
                        },
                        Export {
                            name: "count".into(),
                            parameters: vec![],
                            result: Value::try_from(vec![int]).unwrap(),
                        },
                    ],
                },
                target: TargetConfig::parse("x86_64-pc-windows-msvc").unwrap(),
                linkage: Linkage::Static,
                compiler: "same".into(),
            };
            let exports = &library.interface.exports;
            (library.contract(&exports[0]), library.contract(&exports[1]))
        };
        let (old_make, old_count) = contracts("x");
        let (new_make, new_count) = contracts("y");
        assert_ne!(old_make, new_make);
        assert_eq!(old_count, new_count);
    }

    #[test]
    fn record_identity_requires_consistent_fields_across_exports() {
        let point = |field: &str| {
            Value::try_from(vec![
                ValuePart::Record {
                    name: "Point".into(),
                    fields: vec![field.into()],
                },
                ValuePart::Scalar { ty: Scalar::I32 },
            ])
        };
        let x = point("x").unwrap();
        let y = point("y").unwrap();
        let mut interface = Interface {
            publisher: "example".into(),
            name: "geometry".into(),
            series: "stable".into(),
            templates: vec![],
            traits: vec![],
            exports: vec![
                Export {
                    name: "make".into(),
                    parameters: vec![],
                    result: x.clone(),
                },
                Export {
                    name: "movePoint".into(),
                    parameters: vec![x.clone()],
                    result: x,
                },
            ],
        };
        assert_eq!(interface.records().unwrap().len(), 1);
        interface.exports[1].result = y;
        assert!(interface.validate(TargetConfig::host().unwrap()).is_err());
        assert!(point("x, y").is_err());
        let field = ValuePart::Scalar { ty: Scalar::I32 };
        for fields in [vec!["x".into(), "x".into()], vec!["x".into()]] {
            assert!(
                Value::try_from(vec![
                    ValuePart::Record {
                        name: "Point".into(),
                        fields
                    },
                    field.clone(),
                    field.clone(),
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn template_literals_use_the_artifact_pointer_width() {
        use template::{Binder, Op};
        let narrow = TargetConfig::parse("x86-unknown-linux").unwrap();
        let wide = TargetConfig::parse("x86_64-unknown-linux").unwrap();
        let check = |target, ty, literal| {
            Library::new(
                Interface {
                    publisher: "example".into(),
                    name: "width".into(),
                    series: "stable".into(),
                    exports: vec![],
                    templates: vec![Template {
                        name: Some("read".into()),
                        binders: vec![Binder::Type],
                        predicates: vec![],
                        parameters: vec![],
                        result: vec![Op::Primitive { ty }],
                        body: vec![literal],
                    }],
                    traits: vec![],
                },
                target,
                Linkage::Interface,
            )
        };
        let signed = |negative, low| Op::Integer {
            ty: Scalar::Isize,
            negative,
            high: 0,
            low,
        };
        for (ty, fits, too_big) in [
            (
                Scalar::Usize,
                Op::Literal {
                    value: u32::MAX.into(),
                },
                Op::Literal { value: 1 << 32 },
            ),
            (
                Scalar::Isize,
                signed(false, i32::MAX as u64),
                signed(false, 1 << 31),
            ),
            (
                Scalar::Isize,
                signed(true, 1 << 31),
                signed(true, (1 << 31) + 1),
            ),
        ] {
            check(narrow, ty, fits).unwrap();
            check(wide, ty, too_big).unwrap();
            assert!(check(narrow, ty, too_big).is_err(), "{too_big:?}");
        }
    }

    #[test]
    fn declarations_are_closed_and_unambiguous() {
        let text = r#"publisher="example"
name="frames"
series="stable"
[[exports]]
name="swap"
parameters=[[{kind="tuple", fields=2}, {kind="scalar", ty="i32"}, {kind="scalar", ty="i32"}]]
result=[{kind="tuple", fields=2}, {kind="scalar", ty="i32"}, {kind="scalar", ty="i32"}]"#;
        let mut spec: Interface = toml::from_str(text).unwrap();
        spec.validate(TargetConfig::host().unwrap()).unwrap();
        spec.exports.push(spec.exports[0].clone());
        assert!(spec.validate(TargetConfig::host().unwrap()).is_err());
        for invalid in ["&mut i32", "T", "usize) {}"] {
            assert!(toml::from_str::<Interface>(&text.replace("i32", invalid)).is_err());
        }
        assert!(
            toml::from_str::<Interface>(&text.replace("swap", "a/b"))
                .unwrap()
                .validate(TargetConfig::host().unwrap())
                .is_err()
        );
    }

    fn requirements_library() -> Library {
        let i32_value = || Value::try_from(vec![ValuePart::Scalar { ty: Scalar::I32 }]).unwrap();
        Library {
            interface: Interface {
                publisher: "example".into(),
                name: "frames".into(),
                series: "stable".into(),
                exports: vec![
                    Export {
                        name: "read".into(),
                        parameters: vec![i32_value()],
                        result: i32_value(),
                    },
                    Export {
                        name: "unrelated".into(),
                        parameters: vec![],
                        result: i32_value(),
                    },
                ],
                templates: vec![],
                traits: vec![],
            },
            target: TargetConfig::host().unwrap(),
            linkage: Linkage::Shared,
            compiler: digest(&std::env::current_exe().unwrap()).unwrap(),
        }
    }

    #[test]
    fn client_requirements_are_root_scoped() {
        let old = requirements_library();
        let requirements = old.requirements(&["read"]).unwrap();
        let mut replacement = requirements_library();
        replacement.interface.exports[1].name = "new_export".into();
        replacement.interface.exports[1].result =
            Value::try_from(vec![ValuePart::Scalar { ty: Scalar::U64 }]).unwrap();
        assert_eq!(replacement.check_requirements(&requirements), Ok(()));
    }

    #[test]
    fn client_requirements_reject_missing_or_changed_roots() {
        let old = requirements_library();
        let requirements = old.requirements(&["read"]).unwrap();

        let mut missing = requirements_library();
        missing
            .interface
            .exports
            .retain(|export| export.name != "read");
        assert_eq!(
            missing.check_requirements(&requirements),
            Err(CompatibilityError::MissingExport("read".into()))
        );

        let mut changed = requirements_library();
        changed.interface.exports[0].result =
            Value::try_from(vec![ValuePart::Scalar { ty: Scalar::U64 }]).unwrap();
        assert_eq!(
            changed.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                name: "read".into(),
                difference: ContractDifference::Result,
            })
        );

        let mut changed_parameters = requirements_library();
        changed_parameters.interface.exports[0].parameters = vec![];
        assert_eq!(
            changed_parameters.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                name: "read".into(),
                difference: ContractDifference::Parameters,
            })
        );
    }

    #[test]
    fn client_requirements_reject_identity_changes() {
        let old = requirements_library();
        let requirements = old.requirements(&["read"]).unwrap();
        let mut changed = requirements_library();
        changed.interface.series = "next".into();
        assert_eq!(
            changed.check_requirements(&requirements),
            Err(CompatibilityError::Identity)
        );
    }

    #[test]
    fn client_requirements_round_trip_and_reject_corruption() {
        let library = requirements_library();
        let requirements = library.requirements(&["read"]).unwrap();
        let encoded = requirements.encode().unwrap();
        assert_eq!(
            ClientRequirements::decode(&encoded, library.target).unwrap(),
            requirements
        );

        let mut corrupt = encoded.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(ClientRequirements::decode(&corrupt, library.target).is_err());
        let mut trailing = encoded;
        trailing.push(0);
        assert!(ClientRequirements::decode(&trailing, library.target).is_err());
    }

    #[test]
    fn client_requirements_sidecar_round_trip_gates_replacement() {
        let library = requirements_library();
        let requirements = library.requirements(&["read"]).unwrap();
        let target = library.target;
        let root =
            std::env::temp_dir().join(format!("nia-library-requirements-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let sidecar = root.join("client.nialibrq");
        requirements.write(&sidecar).unwrap();
        assert_eq!(
            ClientRequirements::read(&sidecar, library.target).unwrap(),
            requirements
        );
        let replacement = library.requirements(&["unrelated"]).unwrap();
        replacement.write(&sidecar).unwrap();
        assert_eq!(
            ClientRequirements::read(&sidecar, library.target).unwrap(),
            replacement
        );
        requirements.write(&sidecar).unwrap();

        let index = root.join("interface.nialib");
        let identity = library.identity();
        match library.artifact_paths(&root) {
            ArtifactPaths::Shared { image, imports } => {
                fs::write(image, b"image").unwrap();
                if let Some(imports) = imports {
                    fs::write(imports, b"imports").unwrap();
                }
            }
            _ => unreachable!("requirements fixture uses shared linkage"),
        }
        library.seal(&root).unwrap();
        let import = Import::open_for_requirements_file(&index, target, &sidecar).unwrap();
        assert_eq!(import.library.identity(), identity);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn client_requirements_sidecar_rejects_truncated_data() {
        let library = requirements_library();
        let requirements = library.requirements(&["read"]).unwrap();
        let root = std::env::temp_dir().join(format!(
            "nia-library-requirements-truncated-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let sidecar = root.join("client.nialibrq");
        fs::write(&sidecar, &requirements.encode().unwrap()[..16]).unwrap();
        assert!(ClientRequirements::read(&sidecar, library.target).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
