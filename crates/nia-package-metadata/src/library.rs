// SPDX-License-Identifier: GPL-3.0-or-later
//! Closed, relocatable native library interfaces. Only compiler-owned
//! spellings reach generated bindings. No paths are accepted from metadata.
use nia_target::{Os, TargetConfig};
use record::Record;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_RECORD: usize = 256 * 1024;
const MAX_EXPORTS: usize = 256;
const MAX_LIBRARY_DEPENDENCIES: usize = 256;
mod record;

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
    pub lifecycle: Option<Lifecycle>,
}

/// Source names are consumed at publication. Only the activation requirement
/// crosses the library boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Lifecycle {
    pub init: String,
    pub shutdown: String,
}

impl Selection {
    pub fn validate_lifecycle(&self) -> Result<(), String> {
        let Some(hooks) = &self.lifecycle else {
            return Ok(());
        };
        if self.linkage == Linkage::Interface
            || hooks.init == hooks.shutdown
            || [&hooks.init, &hooks.shutdown].iter().any(|name| {
                !identifier(name) || self.exports.contains(name) || self.templates.contains(name)
            })
        {
            return Err(
                "library lifecycle requires two distinct non-exported native hook names".into(),
            );
        }
        Ok(())
    }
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
    execution: ExecutionContract,
    pub exports: Vec<Export>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatibilityError {
    Identity,
    Activation,
    InvalidRequirements(String),
    InvalidProviderContract(String),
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
    Effects,
    Layout,
    NominalDefinitions,
}

impl ClientRequirements {
    /// Encode a bounded, integrity-checked requirements record for storage
    /// beside a client build.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        Record::Requirements.encode(self)
    }

    /// Write a requirements record to a build-owned sidecar path.
    ///
    /// The caller chooses the path because a client may keep several
    /// requirement snapshots for different target or linkage plans. The
    /// encoded bytes are complete before the file is replaced, so a failed
    /// serialization never publishes a partial record.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let bytes = self.encode()?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temporary = nia_compat::TemporaryFile::create_in(parent, "nia-requirements", "tmp")
            .map_err(|error| {
                format!(
                    "cannot create library requirements beside {}: {error}",
                    path.display()
                )
            })?;
        let temporary_path = temporary.path().to_owned();
        temporary
            .write_all(&bytes)
            .and_then(|()| temporary.sync_all())
            .and_then(|()| temporary.close())
            .map_err(|error| {
                format!(
                    "cannot write library requirements {}: {error}",
                    temporary_path.display()
                )
            })?;
        if let Err(error) = nia_compat::replace_path(&temporary_path, path) {
            return Err(format!(
                "cannot publish library requirements {}: {error}",
                path.display()
            ));
        }
        temporary.persist();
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
        let bytes = Record::Requirements.read(path)?;
        Self::decode(&bytes, target).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// Decode and validate a requirements record without trusting its roots.
    pub fn decode(bytes: &[u8], target: TargetConfig) -> Result<Self, String> {
        let requirements: Self = Record::Requirements.decode(bytes)?;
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
        self.execution.validate(target)?;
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

    fn identity(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.publisher, self.name, self.series, self.epoch
        )
    }
}

/// Compiler-owned module name used to reach one imported native library's
/// generated bindings from a serialized template call.
pub fn library_binding_module_name(identity: &str) -> String {
    format!("nia_library_{}", blake3::hash(identity.as_bytes()).to_hex())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Export {
    pub name: String,
    pub parameters: Vec<Value>,
    pub result: Value,
    pub effects: ExportEffects,
}

/// Interprocedural escape effects of a closed export.
///
/// Each list contains sorted, unique, zero-based indices into the source
/// parameter list. Returns distinguish the success and error channels. The
/// retained lists include values stored by the provider or passed to calls
/// whose bodies are not available to the analysis.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExportEffects {
    pub returned_value_parameters: Vec<u32>,
    pub returned_error_parameters: Vec<u32>,
    pub retained_parameters: Vec<u32>,
    pub returned_value_captured_address_parameters: Vec<u32>,
    pub returned_error_captured_address_parameters: Vec<u32>,
    pub retained_captured_address_parameters: Vec<u32>,
}

/// Prefix order keeps decoding independent of the host call stack. Arity
/// determines each subtree, so no session-local type IDs cross the boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValuePart {
    /// Physical representation facts for the complete value immediately
    /// following this marker. The marker is kept in the prefix encoding so
    /// serialized values carry the same evidence used by replacement checks.
    Layout {
        layout: LayoutNode,
    },
    Scalar {
        ty: Scalar,
    },
    Opaque,
    Pointer {
        is_mutable: bool,
    },
    VolatilePointer {
        is_mutable: bool,
    },
    Vector {
        elem: Scalar,
        lanes: u32,
    },
    Tuple {
        fields: u32,
    },
    Array {
        length: u64,
    },
    Record {
        name: String,
        fields: Vec<String>,
    },
    Enum {
        name: String,
        backing: Scalar,
        variants: Vec<EnumVariant>,
    },
    Optional,
    ErrorUnion,
    Callback {
        parameters: u32,
        abi: CallbackAbi,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EnumVariant {
    /// Source-level variant name.
    pub name: String,
    /// Evaluated discriminant in sign-magnitude form.
    pub tag: EnumTag,
    /// Payload shape and declaration-order field names.
    pub payload: EnumPayload,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct EnumTag {
    /// Whether the discriminant is negative. Negative zero is invalid.
    pub negative: bool,
    /// Upper 64 magnitude bits.
    pub high: u64,
    /// Lower 64 magnitude bits.
    pub low: u64,
}

impl EnumTag {
    fn magnitude(self) -> u128 {
        (u128::from(self.high) << 64) | u128::from(self.low)
    }

    fn spelling(self) -> String {
        let magnitude = self.magnitude();
        if self.negative {
            format!("-{magnitude}")
        } else {
            magnitude.to_string()
        }
    }

    fn validate_for(self, backing: Scalar, target: TargetConfig) -> Result<(), String> {
        let Some(bits) = backing.integer_bits(target) else {
            return Err("enum backing type must be an integer".into());
        };
        if (self.negative && self.magnitude() == 0)
            || (self.negative && !backing.is_signed_integer())
        {
            return Err("enum tag is not representable by its backing type".into());
        }
        let fits = if backing.is_signed_integer() {
            let limit = 1u128 << (bits - 1);
            if self.negative {
                self.magnitude() <= limit
            } else {
                self.magnitude() < limit
            }
        } else if bits == u128::BITS {
            true
        } else {
            self.magnitude() < (1u128 << bits)
        };
        if fits {
            Ok(())
        } else {
            Err("enum tag is not representable by its backing type".into())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EnumPayload {
    /// The variant has no payload.
    Unit,
    /// The variant has positional fields.
    Tuple { fields: u32 },
    /// The variant has named fields in declaration order.
    Named { fields: Vec<String> },
}

/// A target-specific physical representation contract for one value.
///
/// Children are named by their source field, tuple index, or the fixed
/// `element` spelling for an array. Offsets are relative to this node. The
/// representation is deliberately independent of compiler/session IDs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LayoutNode {
    pub size: u64,
    pub align: u64,
    #[serde(default)]
    pub fields: Vec<LayoutField>,
    #[serde(default)]
    pub tag: Option<Box<LayoutNode>>,
    #[serde(default)]
    pub payload_offset: Option<u64>,
    #[serde(default)]
    pub variants: Vec<LayoutVariant>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LayoutField {
    pub name: String,
    pub offset: u64,
    pub layout: LayoutNode,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LayoutVariant {
    pub name: String,
    pub tag: EnumTag,
    pub payload: LayoutNode,
    #[serde(default)]
    pub fields: Vec<LayoutField>,
}

impl LayoutNode {
    fn validate(&self, depth: usize) -> Result<(), String> {
        if depth >= 32 || self.align == 0 || self.fields.len() > 64 {
            return Err("invalid library physical layout".into());
        }
        if self.variants.len() > 256 || (self.variants.is_empty() != self.tag.is_none()) {
            return Err("invalid library enum physical layout".into());
        }
        if let Some(tag) = &self.tag {
            tag.validate(depth + 1)?;
            let mut tags = BTreeSet::new();
            let mut names = BTreeSet::new();
            let has_payload = self
                .variants
                .iter()
                .any(|variant| !variant.fields.is_empty());
            if has_payload != self.payload_offset.is_some() {
                return Err("invalid library enum payload offset".into());
            }
            let payload_offset = self.payload_offset.unwrap_or(0);
            if !tag.fields.is_empty()
                || tag.tag.is_some()
                || payload_offset > self.size
                || (has_payload && payload_offset < tag.size)
                || tag.size > self.size
                || self.align < tag.align
            {
                return Err("enum layout exceeds its storage".into());
            }
            let mut payload_end = payload_offset;
            let mut payload_align = 1;
            for variant in &self.variants {
                if (!identifier(&variant.name) && variant.name != "_")
                    || !names.insert(&variant.name)
                    || !tags.insert(variant.tag)
                    || (variant.tag.negative && variant.tag.magnitude() == 0)
                {
                    return Err("invalid library enum variant layout".into());
                }
                variant.payload.validate(depth + 1)?;
                validate_layout_fields(&variant.fields, variant.payload.size, depth + 1)?;
                payload_align = payload_align.max(variant.payload.align);
                payload_end = payload_end.max(
                    payload_offset
                        .checked_add(variant.payload.size)
                        .ok_or("library enum layout overflows")?,
                );
            }
            if has_payload
                && (!payload_offset.is_multiple_of(payload_align)
                    || payload_end > self.size
                    || self.align < payload_align)
            {
                return Err("enum payload exceeds its storage".into());
            }
        }
        validate_layout_fields(&self.fields, self.size, depth)?;
        Ok(())
    }

    fn canonical(&self, output: &mut String) {
        use std::fmt::Write;
        write!(output, "{}:{}[", self.size, self.align).unwrap();
        for field in &self.fields {
            write!(output, "{}@{}:", field.name, field.offset).unwrap();
            field.layout.canonical(output);
            output.push(';');
        }
        if let Some(tag) = &self.tag {
            write!(output, "tag=").unwrap();
            tag.canonical(output);
            match self.payload_offset {
                Some(offset) => write!(output, "@{offset}{{").unwrap(),
                None => output.push_str("@-{"),
            }
            for variant in &self.variants {
                write!(output, "{}#{}:", variant.name, variant.tag.spelling()).unwrap();
                variant.payload.canonical(output);
                output.push('{');
                for field in &variant.fields {
                    write!(output, "{}@{}:", field.name, field.offset).unwrap();
                    field.layout.canonical(output);
                    output.push(';');
                }
                output.push('}');
            }
            output.push('}');
        }
        output.push(']');
    }
}

fn validate_layout_fields(fields: &[LayoutField], size: u64, depth: usize) -> Result<(), String> {
    let mut names = BTreeSet::new();
    let mut ranges = fields.iter().collect::<Vec<_>>();
    ranges.sort_by_key(|field| field.offset);
    let mut end = 0;
    for field in fields {
        if !identifier(&field.name)
            && field.name != "element"
            && !field.name.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err("invalid library physical layout field".into());
        }
        if !names.insert(&field.name)
            || field.layout.align == 0
            || field.offset % field.layout.align != 0
            || field.offset > size
            || field.layout.size > size - field.offset
        {
            return Err("invalid library physical layout field placement".into());
        }
        field.layout.validate(depth + 1)?;
    }
    for field in ranges {
        if field.offset < end {
            return Err("overlapping library physical layout fields".into());
        }
        end = field
            .offset
            .checked_add(field.layout.size)
            .ok_or("library physical layout overflows")?;
    }
    Ok(())
}

/// Calling convention of a thin callback crossing a library boundary.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CallbackAbi {
    Nia,
    C,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ValueType {
    Scalar(Scalar),
    Opaque,
    Pointer {
        is_mutable: bool,
        elem: Box<Self>,
    },
    VolatilePointer {
        is_mutable: bool,
        elem: Box<Self>,
    },
    Vector {
        elem: Scalar,
        lanes: u32,
    },
    Tuple(Vec<Self>),
    Array {
        length: u64,
        elem: Box<Self>,
    },
    Record {
        name: String,
        fields: Vec<(String, Self)>,
    },
    Enum {
        name: String,
        backing: Scalar,
        variants: Vec<(EnumVariant, Vec<(String, Self)>)>,
    },
    Optional(Box<Self>),
    ErrorUnion {
        error: Box<Self>,
        value: Box<Self>,
    },
    Callback {
        parameters: Vec<Self>,
        result: Box<Self>,
        abi: CallbackAbi,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CompatibilityFlow {
    /// The replacement receives a value produced by the old client.
    ProviderConsumes,
    /// The replacement produces a value consumed by the old client.
    ProviderProduces,
}

impl CompatibilityFlow {
    fn reversed(self) -> Self {
        match self {
            Self::ProviderConsumes => Self::ProviderProduces,
            Self::ProviderProduces => Self::ProviderConsumes,
        }
    }
}

impl ValueType {
    fn parse(parts: &[ValuePart], next: &mut usize, depth: usize) -> Result<Self, String> {
        if depth >= 32 {
            return Err("library value exceeds type nesting limit".into());
        }
        let part = parts.get(*next).ok_or("missing library type operand")?;
        *next += 1;
        let child = |next: &mut usize| Self::parse(parts, next, depth + 1);
        match part {
            ValuePart::Scalar { ty } => Ok(Self::Scalar(*ty)),
            ValuePart::Opaque => Ok(Self::Opaque),
            ValuePart::Pointer { is_mutable } => {
                let elem = child(next)?;
                if elem.is_unsized() && !matches!(elem, Self::Opaque) {
                    return Err("opaque library type must be the direct pointee".into());
                }
                Ok(Self::Pointer {
                    is_mutable: *is_mutable,
                    elem: Box::new(elem),
                })
            }
            ValuePart::VolatilePointer { is_mutable } => {
                let elem = child(next)?;
                if elem.is_unsized() && !matches!(elem, Self::Opaque) {
                    return Err("opaque library type must be the direct pointee".into());
                }
                Ok(Self::VolatilePointer {
                    is_mutable: *is_mutable,
                    elem: Box::new(elem),
                })
            }
            ValuePart::Vector { elem, lanes } if *elem != Scalar::Char && *lanes != 0 => {
                Ok(Self::Vector {
                    elem: *elem,
                    lanes: *lanes,
                })
            }
            ValuePart::Tuple { fields } if *fields != 1 && *fields <= 64 => {
                let fields = (0..*fields)
                    .map(|_| child(next))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Self::Tuple(fields))
            }
            ValuePart::Array { length } => Ok(Self::Array {
                length: *length,
                elem: Box::new(child(next)?),
            }),
            ValuePart::Record { name, fields }
                if identifier(name)
                    && name != "niaProvider"
                    && !reserved_binding_name(name)
                    && fields.len() <= 64 =>
            {
                let mut seen = BTreeSet::new();
                if fields
                    .iter()
                    .any(|field| !identifier(field) || !seen.insert(field))
                {
                    return Err(format!("invalid or duplicate field in {name}"));
                }
                let fields = fields
                    .iter()
                    .map(|field| Ok((field.clone(), child(next)?)))
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(Self::Record {
                    name: name.clone(),
                    fields,
                })
            }
            ValuePart::Enum {
                name,
                backing,
                variants,
            } if identifier(name)
                && name != "niaProvider"
                && !reserved_binding_name(name)
                && !variants.is_empty()
                && variants.len() <= 256 =>
            {
                if !backing.is_integer() {
                    return Err("enum backing type must be an integer".into());
                }
                let mut names = BTreeSet::new();
                let mut tags = BTreeSet::new();
                let mut parsed = Vec::with_capacity(variants.len());
                for variant in variants {
                    if !identifier(&variant.name)
                        || variant.name == "_"
                        || !names.insert(&variant.name)
                        || !tags.insert(variant.tag)
                    {
                        return Err("invalid or duplicate enum variant".into());
                    }
                    let field_names = match &variant.payload {
                        EnumPayload::Unit => Vec::new(),
                        EnumPayload::Tuple { fields } if (1..=64).contains(fields) => {
                            (0..*fields).map(|index| index.to_string()).collect()
                        }
                        EnumPayload::Named { fields } if (1..=64).contains(&fields.len()) => {
                            let mut seen = BTreeSet::new();
                            if fields
                                .iter()
                                .any(|field| !identifier(field) || !seen.insert(field))
                            {
                                return Err("invalid or duplicate enum payload field".into());
                            }
                            fields.clone()
                        }
                        _ => return Err("invalid enum payload shape".into()),
                    };
                    let fields = field_names
                        .into_iter()
                        .map(|field| Ok((field, child(next)?)))
                        .collect::<Result<Vec<_>, String>>()?;
                    parsed.push((variant.clone(), fields));
                }
                Ok(Self::Enum {
                    name: name.clone(),
                    backing: *backing,
                    variants: parsed,
                })
            }
            ValuePart::Optional => Ok(Self::Optional(Box::new(child(next)?))),
            ValuePart::ErrorUnion => Ok(Self::ErrorUnion {
                error: Box::new(child(next)?),
                value: Box::new(child(next)?),
            }),
            ValuePart::Callback { parameters, abi } if *parameters <= 64 => {
                let parameters = (0..*parameters)
                    .map(|_| child(next))
                    .collect::<Result<Vec<_>, _>>()?;
                let result = Box::new(child(next)?);
                Ok(Self::Callback {
                    parameters,
                    result,
                    abi: *abi,
                })
            }
            _ => Err("invalid library type shape".into()),
        }
    }

    fn spelling(&self) -> String {
        match self {
            Self::Scalar(ty) => ty.spelling().to_owned(),
            Self::Opaque => "opaque".into(),
            Self::Pointer { is_mutable, elem } => {
                let prefix = if *is_mutable { "&mut " } else { "&" };
                format!("{prefix}{}", elem.nested_spelling())
            }
            Self::VolatilePointer { is_mutable, elem } => {
                let prefix = if *is_mutable { "^mut " } else { "^" };
                format!("{prefix}{}", elem.nested_spelling())
            }
            Self::Vector { elem, lanes } => format!("{}x{lanes}", elem.spelling()),
            Self::Tuple(fields) => format!(
                "({})",
                fields
                    .iter()
                    .map(Self::spelling)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Array { length, elem } => {
                format!("[{}; {length}]", elem.spelling())
            }
            Self::Record { name, .. } => name.clone(),
            Self::Enum { name, .. } => name.clone(),
            Self::Optional(elem) => format!("?{}", elem.nested_spelling()),
            Self::ErrorUnion { error, value } => {
                let error = match error.as_ref() {
                    Self::ErrorUnion { .. } => format!("({})", error.spelling()),
                    _ => error.spelling(),
                };
                format!("{error}!{}", value.spelling())
            }
            Self::Callback {
                parameters,
                result,
                abi,
            } => {
                let prefix = match abi {
                    CallbackAbi::Nia => "&fun",
                    CallbackAbi::C => "&extern fun",
                };
                format!(
                    "{prefix}({}) {}",
                    parameters
                        .iter()
                        .map(Self::spelling)
                        .collect::<Vec<_>>()
                        .join(", "),
                    result.spelling()
                )
            }
        }
    }

    fn nested_spelling(&self) -> String {
        match self {
            // The type grammar gives `!` lower precedence than pointers and
            // optionals, so parenthesize it when it is their operand.
            Self::ErrorUnion { .. } => format!("({})", self.spelling()),
            _ => self.spelling(),
        }
    }

    fn is_unsized(&self) -> bool {
        match self {
            Self::Opaque => true,
            Self::Pointer { .. }
            | Self::VolatilePointer { .. }
            | Self::Scalar(_)
            | Self::Vector { .. } => false,
            Self::Tuple(fields) => fields.iter().any(Self::is_unsized),
            Self::Array { elem, .. } | Self::Optional(elem) => elem.is_unsized(),
            Self::Record { fields, .. } => fields.iter().any(|(_, field)| field.is_unsized()),
            Self::Enum { variants, .. } => variants
                .iter()
                .any(|(_, fields)| fields.iter().any(|(_, field)| field.is_unsized())),
            Self::ErrorUnion { error, value } => error.is_unsized() || value.is_unsized(),
            Self::Callback {
                parameters, result, ..
            } => result.is_unsized() || parameters.iter().any(Self::is_unsized),
        }
    }

    fn validate_layout(&self, layout: &LayoutNode) -> Result<(), String> {
        let validate_fields = |expected: &[(String, Self)], actual: &[LayoutField]| {
            if expected.len() != actual.len() {
                return Err("library type and physical layout fields disagree".into());
            }
            for (name, ty) in expected {
                let field = actual
                    .iter()
                    .find(|field| field.name == *name)
                    .ok_or("library type is missing a physical field")?;
                ty.validate_layout(&field.layout)?;
            }
            Ok(())
        };
        match self {
            Self::Tuple(fields) => {
                if layout.tag.is_some() || layout.fields.len() != fields.len() {
                    return Err("tuple type and physical layout disagree".into());
                }
                let named = fields
                    .iter()
                    .enumerate()
                    .map(|(index, ty)| (index.to_string(), ty.clone()))
                    .collect::<Vec<_>>();
                validate_fields(&named, &layout.fields)
            }
            Self::Record { fields, .. } => {
                if layout.tag.is_some() {
                    return Err("record type and physical layout disagree".into());
                }
                validate_fields(fields, &layout.fields)
            }
            Self::Enum {
                variants, backing, ..
            } => {
                layout
                    .tag
                    .as_deref()
                    .ok_or("enum type is missing its physical tag layout")?;
                if !layout.fields.is_empty() || variants.len() != layout.variants.len() {
                    return Err("enum type and physical layout disagree".into());
                }
                if !backing.is_integer() {
                    return Err("enum backing type must be an integer".into());
                }
                for ((expected, fields), actual) in variants.iter().zip(&layout.variants) {
                    if expected.name != actual.name || expected.tag != actual.tag {
                        return Err("enum type and physical variant layout disagree".into());
                    }
                    let expected_fields = match &expected.payload {
                        EnumPayload::Unit => Vec::new(),
                        EnumPayload::Tuple { .. } | EnumPayload::Named { .. } => fields.clone(),
                    };
                    if !actual.payload.fields.is_empty()
                        || actual.payload.tag.is_some()
                        || actual.fields.len() != expected_fields.len()
                    {
                        return Err("enum payload and physical layout disagree".into());
                    }
                    validate_fields(&expected_fields, &actual.fields)?;
                }
                Ok(())
            }
            Self::Pointer { elem, .. }
            | Self::VolatilePointer { elem, .. }
            | Self::Array { elem, .. }
            | Self::Optional(elem)
                if elem.contains_enum() =>
            {
                Err("physical layout does not describe nested enum storage".into())
            }
            Self::ErrorUnion { error, value } if error.contains_enum() || value.contains_enum() => {
                Err("physical layout does not describe nested enum storage".into())
            }
            Self::Callback {
                parameters, result, ..
            } if parameters.iter().any(Self::contains_enum) || result.contains_enum() => {
                Err("physical layout does not describe nested enum storage".into())
            }
            _ => {
                if !layout.fields.is_empty() || layout.tag.is_some() {
                    return Err("scalar type and physical layout disagree".into());
                }
                Ok(())
            }
        }
    }

    fn validate_layout_for_target(
        &self,
        layout: &LayoutNode,
        target: TargetConfig,
    ) -> Result<(), String> {
        self.validate_layout(layout)?;
        match self {
            Self::Tuple(fields) => {
                for (index, ty) in fields.iter().enumerate() {
                    let name = index.to_string();
                    let field = layout
                        .fields
                        .iter()
                        .find(|field| field.name == name)
                        .ok_or("tuple type is missing a physical field")?;
                    ty.validate_layout_for_target(&field.layout, target)?;
                }
            }
            Self::Record { fields, .. } => {
                for (name, ty) in fields {
                    let field = layout
                        .fields
                        .iter()
                        .find(|field| field.name == *name)
                        .ok_or("record type is missing a physical field")?;
                    ty.validate_layout_for_target(&field.layout, target)?;
                }
            }
            Self::Enum {
                backing, variants, ..
            } => {
                let tag = layout
                    .tag
                    .as_deref()
                    .ok_or("enum type is missing its physical tag layout")?;
                let bits = backing
                    .integer_bits(target)
                    .ok_or("enum backing type must be an integer")?;
                if tag.size != u64::from(bits / 8) {
                    return Err("enum tag layout disagrees with its backing type".into());
                }
                for ((_, fields), physical) in variants.iter().zip(&layout.variants) {
                    for (name, ty) in fields {
                        let field = physical
                            .fields
                            .iter()
                            .find(|field| field.name == *name)
                            .ok_or("enum payload is missing a physical field")?;
                        ty.validate_layout_for_target(&field.layout, target)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn contains_enum(&self) -> bool {
        match self {
            Self::Enum { .. } => true,
            Self::Tuple(fields) => fields.iter().any(Self::contains_enum),
            Self::Array { elem, .. }
            | Self::Optional(elem)
            | Self::Pointer { elem, .. }
            | Self::VolatilePointer { elem, .. } => elem.contains_enum(),
            Self::Record { fields, .. } => fields.iter().any(|(_, field)| field.contains_enum()),
            Self::ErrorUnion { error, value } => error.contains_enum() || value.contains_enum(),
            Self::Callback {
                parameters, result, ..
            } => parameters.iter().any(Self::contains_enum) || result.contains_enum(),
            Self::Scalar(_) | Self::Opaque | Self::Vector { .. } => false,
        }
    }

    fn may_carry_address_provenance(&self) -> bool {
        match self {
            Self::Callback { .. } | Self::Pointer { .. } | Self::VolatilePointer { .. } => true,
            Self::Scalar(scalar) => scalar.is_integer(),
            Self::Vector { elem, .. } => elem.is_integer(),
            Self::Array { elem, .. } | Self::Optional(elem) => elem.may_carry_address_provenance(),
            Self::Tuple(fields) => fields.iter().any(Self::may_carry_address_provenance),
            Self::Record { fields, .. } => fields
                .iter()
                .any(|(_, field)| field.may_carry_address_provenance()),
            Self::Enum { variants, .. } => variants.iter().any(|(_, fields)| {
                fields
                    .iter()
                    .any(|(_, field)| field.may_carry_address_provenance())
            }),
            Self::ErrorUnion { error, value } => {
                error.may_carry_address_provenance() || value.may_carry_address_provenance()
            }
            Self::Opaque => false,
        }
    }

    fn compatible(
        old: &Self,
        replacement: &Self,
        flow: CompatibilityFlow,
        inside_callback: bool,
        seen: &mut BTreeSet<(String, String, CompatibilityFlow, bool)>,
    ) -> bool {
        let key = (
            old.spelling(),
            replacement.spelling(),
            flow,
            inside_callback,
        );
        if !seen.insert(key) {
            return true;
        }
        match (old, replacement) {
            (Self::Scalar(old), Self::Scalar(replacement)) => old == replacement,
            (Self::Opaque, Self::Opaque) => true,
            (
                Self::Pointer {
                    is_mutable: old_mutable,
                    elem: old_elem,
                },
                Self::Pointer {
                    is_mutable: replacement_mutable,
                    elem: replacement_elem,
                },
            ) => {
                let mutability = if inside_callback {
                    match flow {
                        CompatibilityFlow::ProviderConsumes => !replacement_mutable || *old_mutable,
                        CompatibilityFlow::ProviderProduces => !old_mutable || *replacement_mutable,
                    }
                } else {
                    old_mutable == replacement_mutable
                };
                mutability
                    && Self::compatible(old_elem, replacement_elem, flow, inside_callback, seen)
            }
            (
                Self::VolatilePointer {
                    is_mutable: old_mutable,
                    elem: old_elem,
                },
                Self::VolatilePointer {
                    is_mutable: replacement_mutable,
                    elem: replacement_elem,
                },
            ) => {
                old_mutable == replacement_mutable
                    && Self::compatible(old_elem, replacement_elem, flow, inside_callback, seen)
            }
            (
                Self::Vector {
                    elem: old_elem,
                    lanes: old_lanes,
                },
                Self::Vector {
                    elem: replacement_elem,
                    lanes: replacement_lanes,
                },
            ) => old_elem == replacement_elem && old_lanes == replacement_lanes,
            (Self::Tuple(old), Self::Tuple(replacement)) => {
                old.len() == replacement.len()
                    && old.iter().zip(replacement).all(|(old, replacement)| {
                        Self::compatible(old, replacement, flow, inside_callback, seen)
                    })
            }
            (
                Self::Array {
                    length: old_length,
                    elem: old_elem,
                },
                Self::Array {
                    length: replacement_length,
                    elem: replacement_elem,
                },
            ) => {
                old_length == replacement_length
                    && Self::compatible(old_elem, replacement_elem, flow, inside_callback, seen)
            }
            (
                Self::Record {
                    name: old_name,
                    fields: old_fields,
                },
                Self::Record {
                    name: replacement_name,
                    fields: replacement_fields,
                },
            ) => {
                old_name == replacement_name
                    && old_fields.len() == replacement_fields.len()
                    && old_fields.iter().zip(replacement_fields).all(
                        |((old_name, old), (replacement_name, replacement))| {
                            old_name == replacement_name
                                && Self::compatible(old, replacement, flow, inside_callback, seen)
                        },
                    )
            }
            (
                Self::Enum {
                    name: old_name,
                    backing: old_backing,
                    variants: old_variants,
                },
                Self::Enum {
                    name: replacement_name,
                    backing: replacement_backing,
                    variants: replacement_variants,
                },
            ) => {
                old_name == replacement_name
                    && old_backing == replacement_backing
                    && old_variants.len() == replacement_variants.len()
                    && old_variants.iter().zip(replacement_variants).all(
                        |((old_variant, old_fields), (new_variant, new_fields))| {
                            old_variant == new_variant
                                && old_fields.len() == new_fields.len()
                                && old_fields.iter().zip(new_fields).all(
                                    |((old_name, old), (new_name, new))| {
                                        old_name == new_name
                                            && Self::compatible(
                                                old,
                                                new,
                                                flow,
                                                inside_callback,
                                                seen,
                                            )
                                    },
                                )
                        },
                    )
            }
            (Self::Optional(old), Self::Optional(replacement)) => {
                Self::compatible(old, replacement, flow, inside_callback, seen)
            }
            (
                Self::ErrorUnion {
                    error: old_error,
                    value: old_value,
                },
                Self::ErrorUnion {
                    error: replacement_error,
                    value: replacement_value,
                },
            ) => {
                Self::compatible(old_error, replacement_error, flow, inside_callback, seen)
                    && Self::compatible(old_value, replacement_value, flow, inside_callback, seen)
            }
            (
                Self::Callback {
                    parameters: old_parameters,
                    result: old_result,
                    abi: old_abi,
                },
                Self::Callback {
                    parameters: replacement_parameters,
                    result: replacement_result,
                    abi: replacement_abi,
                },
            ) => {
                old_abi == replacement_abi
                    && old_parameters.len() == replacement_parameters.len()
                    && old_parameters.iter().zip(replacement_parameters).all(
                        |(old, replacement)| {
                            Self::compatible(old, replacement, flow.reversed(), true, seen)
                        },
                    )
                    && Self::compatible(old_result, replacement_result, flow, true, seen)
            }
            _ => false,
        }
    }

    fn c_abi_value(&self, target: TargetConfig, is_return: bool) -> bool {
        match self {
            Self::Scalar(Scalar::Bool | Scalar::Char) => false,
            Self::Scalar(Scalar::I128 | Scalar::U128) => target.arch() != nia_target::Arch::X86,
            Self::Scalar(_) | Self::Pointer { .. } | Self::VolatilePointer { .. } => true,
            Self::Tuple(fields) => is_return && fields.is_empty(),
            Self::Callback {
                parameters,
                result,
                abi: CallbackAbi::C,
            } => {
                parameters
                    .iter()
                    .all(|parameter| parameter.c_abi_value(target, false))
                    && result.c_abi_value(target, true)
            }
            Self::Opaque
            | Self::Vector { .. }
            | Self::Array { .. }
            | Self::Record { .. }
            | Self::Enum { .. }
            | Self::Optional(_)
            | Self::ErrorUnion { .. }
            | Self::Callback {
                abi: CallbackAbi::Nia,
                ..
            } => false,
        }
    }

    fn validate_callbacks(&self, target: TargetConfig) -> Result<(), String> {
        match self {
            Self::Callback {
                parameters,
                result,
                abi: CallbackAbi::C,
            } => {
                for (index, parameter) in parameters.iter().enumerate() {
                    if !parameter.c_abi_value(target, false) {
                        return Err(format!(
                            "unsupported C callback parameter type `{}` at position {}",
                            parameter.spelling(),
                            index + 1
                        ));
                    }
                }
                if !result.c_abi_value(target, true) {
                    return Err(format!(
                        "unsupported C callback result type `{}`",
                        result.spelling()
                    ));
                }
                for parameter in parameters {
                    parameter.validate_callbacks(target)?;
                }
                result.validate_callbacks(target)
            }
            Self::Callback {
                parameters,
                result,
                abi: CallbackAbi::Nia,
            } => {
                for parameter in parameters {
                    parameter.validate_callbacks(target)?;
                }
                result.validate_callbacks(target)
            }
            Self::Pointer { elem, .. } | Self::VolatilePointer { elem, .. } => {
                elem.validate_callbacks(target)
            }
            Self::Tuple(fields) => {
                for field in fields {
                    field.validate_callbacks(target)?;
                }
                Ok(())
            }
            Self::Array { elem, .. } | Self::Optional(elem) => elem.validate_callbacks(target),
            Self::Record { fields, .. } => {
                for (_, field) in fields {
                    field.validate_callbacks(target)?;
                }
                Ok(())
            }
            Self::Enum { variants, .. } => {
                for (_, fields) in variants {
                    for (_, field) in fields {
                        field.validate_callbacks(target)?;
                    }
                }
                Ok(())
            }
            Self::ErrorUnion { error, value } => {
                error.validate_callbacks(target)?;
                value.validate_callbacks(target)
            }
            Self::Scalar(_) | Self::Opaque | Self::Vector { .. } => Ok(()),
        }
    }

    fn validate_enum_tags(&self, target: TargetConfig) -> Result<(), String> {
        match self {
            Self::Enum {
                backing, variants, ..
            } => {
                let mut tags = BTreeSet::new();
                for (variant, fields) in variants {
                    variant.tag.validate_for(*backing, target)?;
                    if !tags.insert(variant.tag) {
                        return Err("duplicate enum variant tag".into());
                    }
                    for (_, field) in fields {
                        field.validate_enum_tags(target)?;
                    }
                }
                Ok(())
            }
            Self::Tuple(fields)
            | Self::Callback {
                parameters: fields, ..
            } => {
                for field in fields {
                    field.validate_enum_tags(target)?;
                }
                if let Self::Callback { result, .. } = self {
                    result.validate_enum_tags(target)?;
                }
                Ok(())
            }
            Self::Array { elem, .. }
            | Self::Optional(elem)
            | Self::Pointer { elem, .. }
            | Self::VolatilePointer { elem, .. } => elem.validate_enum_tags(target),
            Self::Record { fields, .. } => {
                for (_, field) in fields {
                    field.validate_enum_tags(target)?;
                }
                Ok(())
            }
            Self::ErrorUnion { error, value } => {
                error.validate_enum_tags(target)?;
                value.validate_enum_tags(target)
            }
            Self::Scalar(_) | Self::Opaque | Self::Vector { .. } => Ok(()),
        }
    }

    fn validate_boundary(&self) -> Result<(), String> {
        match self {
            Self::Pointer { elem, .. } | Self::VolatilePointer { elem, .. }
                if matches!(elem.as_ref(), Self::Opaque) =>
            {
                Ok(())
            }
            Self::Pointer { .. } | Self::VolatilePointer { .. } | Self::Opaque => {
                Err("pointers and opaque values require an explicit boundary contract".into())
            }
            Self::Callback {
                parameters,
                result,
                abi: CallbackAbi::C,
            } => {
                for parameter in parameters {
                    if !matches!(parameter, Self::Pointer { elem, .. } | Self::VolatilePointer { elem, .. } if matches!(elem.as_ref(), Self::Opaque))
                    {
                        parameter.validate_boundary()?;
                    }
                }
                result.validate_boundary()
            }
            Self::Callback {
                parameters,
                result,
                abi: CallbackAbi::Nia,
            } => {
                for parameter in parameters {
                    parameter.validate_boundary()?;
                }
                result.validate_boundary()
            }
            Self::Tuple(fields) => {
                for field in fields {
                    field.validate_boundary()?;
                }
                Ok(())
            }
            Self::Array { elem, .. } | Self::Optional(elem) => elem.validate_boundary(),
            Self::Record { fields, .. } => {
                for (_, field) in fields {
                    field.validate_boundary()?;
                }
                Ok(())
            }
            Self::Enum { variants, .. } => {
                for (_, fields) in variants {
                    for (_, field) in fields {
                        field.validate_boundary()?;
                    }
                }
                Ok(())
            }
            Self::ErrorUnion { error, value } => {
                error.validate_boundary()?;
                value.validate_boundary()
            }
            Self::Scalar(_) | Self::Vector { .. } => Ok(()),
        }
    }

    fn collect_records(&self, records: &mut BTreeMap<String, String>) -> Result<(), String> {
        match self {
            Self::Pointer { elem, .. }
            | Self::VolatilePointer { elem, .. }
            | Self::Array { elem, .. }
            | Self::Optional(elem) => elem.collect_records(records)?,
            Self::Tuple(fields) => {
                for field in fields {
                    field.collect_records(records)?;
                }
            }
            Self::Record { name, fields } => {
                for (_, field) in fields {
                    field.collect_records(records)?;
                }
                let body = fields
                    .iter()
                    .map(|(field, ty)| format!("{field}: {}", ty.spelling()))
                    .collect::<Vec<_>>()
                    .join(", ");
                let declaration = format!("struct {name} {{ {body} }}");
                if records
                    .get(name)
                    .is_some_and(|previous| previous != &declaration)
                {
                    return Err(format!("conflicting definitions of {name}"));
                }
                records.insert(name.clone(), declaration);
            }
            Self::Enum {
                name,
                backing,
                variants,
            } => {
                let mut declarations = Vec::with_capacity(variants.len());
                for (variant, fields) in variants {
                    for (_, ty) in fields {
                        ty.collect_records(records)?;
                    }
                    let payload = match &variant.payload {
                        EnumPayload::Unit => String::new(),
                        EnumPayload::Tuple { .. } => format!(
                            "({})",
                            fields
                                .iter()
                                .map(|(_, ty)| ty.spelling())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        EnumPayload::Named { .. } => format!(
                            " {{ {} }}",
                            fields
                                .iter()
                                .map(|(field, ty)| format!("{field}: {}", ty.spelling()))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    };
                    declarations.push(format!(
                        "{}{} = {}",
                        variant.name,
                        payload,
                        variant.tag.spelling()
                    ));
                }
                let declaration = format!(
                    "enum {name}: {} {{ {} }}",
                    backing.spelling(),
                    declarations.join(", ")
                );
                if records
                    .get(name)
                    .is_some_and(|previous| previous != &declaration)
                {
                    return Err(format!("conflicting definitions of {name}"));
                }
                records.insert(name.clone(), declaration);
            }
            Self::ErrorUnion { error, value } => {
                error.collect_records(records)?;
                value.collect_records(records)?;
            }
            Self::Callback {
                parameters, result, ..
            } => {
                for parameter in parameters {
                    parameter.collect_records(records)?;
                }
                result.collect_records(records)?;
            }
            Self::Scalar(_) | Self::Opaque | Self::Vector { .. } => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Value {
    parts: Vec<ValuePart>,
    #[serde(skip)]
    spelling: String,
    #[serde(skip)]
    records: BTreeMap<String, String>,
    #[serde(skip)]
    ty: ValueType,
    #[serde(skip)]
    layout: Option<LayoutNode>,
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
    fn is_integer(self) -> bool {
        matches!(
            self,
            Self::I8
                | Self::U8
                | Self::I16
                | Self::U16
                | Self::I32
                | Self::U32
                | Self::I64
                | Self::U64
                | Self::I128
                | Self::U128
                | Self::Isize
                | Self::Usize
        )
    }

    fn is_signed_integer(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::I128 | Self::Isize
        )
    }

    fn integer_bits(self, target: TargetConfig) -> Option<u32> {
        Some(match self {
            Self::I8 | Self::U8 => 8,
            Self::I16 | Self::U16 => 16,
            Self::I32 | Self::U32 => 32,
            Self::I64 | Self::U64 => 64,
            Self::I128 | Self::U128 => 128,
            Self::Isize | Self::Usize => target.pointer_width(),
            _ => return None,
        })
    }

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

    fn validate_callbacks(&self, target: TargetConfig) -> Result<(), String> {
        self.ty.validate_callbacks(target)
    }

    fn validate_enum_tags(&self, target: TargetConfig) -> Result<(), String> {
        self.ty.validate_enum_tags(target)
    }

    /// Whether escape analysis must track this boundary value for address provenance.
    pub fn may_carry_address_provenance(&self) -> bool {
        self.ty.may_carry_address_provenance()
    }

    /// Physical layout evidence carried by a compiler-produced value.
    pub fn layout(&self) -> Option<&LayoutNode> {
        self.layout.as_ref()
    }

    fn layout_canonical(&self) -> Option<String> {
        let mut result = String::new();
        self.layout.as_ref()?.canonical(&mut result);
        Some(result)
    }

    /// Build a value while retaining target-specific layout evidence produced
    /// by the compiler's layout query.
    pub fn try_from_parts_with_layout(
        parts: Vec<ValuePart>,
        layout: LayoutNode,
    ) -> Result<Self, String> {
        Self::try_from(parts)?.with_layout(layout)
    }

    pub fn with_layout(mut self, layout: LayoutNode) -> Result<Self, String> {
        layout.validate(0)?;
        if self.layout.is_some() {
            return Err("library value already contains layout evidence".into());
        }
        self.ty.validate_layout(&layout)?;
        self.parts.insert(
            0,
            ValuePart::Layout {
                layout: layout.clone(),
            },
        );
        self.layout = Some(layout);
        Ok(self)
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
        let mut layout = None;
        let mut type_parts = Vec::with_capacity(parts.len());
        for (index, part) in parts.iter().enumerate() {
            if let ValuePart::Layout { layout: candidate } = part {
                if index != 0 || layout.replace(candidate.clone()).is_some() {
                    return Err("library value has duplicate or misplaced layout evidence".into());
                }
                candidate.validate(0)?;
            } else {
                type_parts.push(part.clone());
            }
        }
        let mut next = 0;
        let ty = ValueType::parse(&type_parts, &mut next, 0)?;
        if next != type_parts.len() {
            return Err("expected one complete library value".into());
        }
        if ty.is_unsized() {
            return Err("opaque library value must be behind a pointer".into());
        }
        let spelling = ty.spelling();
        if let Some(layout) = &layout {
            ty.validate_layout(layout)?;
        }
        let mut records = BTreeMap::new();
        ty.collect_records(&mut records)?;
        Ok(Self {
            parts,
            spelling,
            records,
            ty,
            layout,
        })
    }
}

/// A source-free package edge carried by a published library.
///
/// `index_path` is relative to the containing library package and identifies
/// a bundled child index. Native calls are guarded by the exact roots this
/// library compiled against. Interface-only dependencies have no native
/// requirements.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NativeDependency {
    pub alias: String,
    pub identity: String,
    pub index_path: String,
    pub requirements: Option<ClientRequirements>,
}

impl NativeDependency {
    fn validate(&self, target: TargetConfig) -> Result<(), String> {
        let parts = self.identity.split('.').collect::<Vec<_>>();
        if !identifier(&self.alias)
            || parts.len() != 4
            || !parts[..3].iter().all(|part| identifier(part))
            || parts[3].parse::<u32>().ok() != Some(nia_compat::PROTOCOL_EPOCH)
        {
            return Err("invalid native library dependency identity or alias".into());
        }
        let path = self.index_path.as_str();
        let directory = blake3::hash(self.identity.as_bytes()).to_hex();
        if path != format!("dependencies/{directory}/interface.nialib") {
            return Err("invalid native library dependency index path".into());
        }
        if let Some(requirements) = &self.requirements {
            requirements.validate()?;
            if requirements.identity() != self.identity || requirements.target != target.name() {
                return Err(
                    "native library dependency requirements identity or target mismatch".into(),
                );
            }
        }
        Ok(())
    }
}

/// Publication fixes the execution environment for a given target. Keep
/// the evidence explicit at persistence and query boundaries. Never use
/// untrusted metadata to choose codegen settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionContract {
    cpu: String,
    features: u32,
    minimum_os: Option<String>,
    runtime: String,
    activation: bool,
}

impl ExecutionContract {
    fn baseline(target: TargetConfig, activation: bool) -> Self {
        Self {
            cpu: target.baseline_cpu().into(),
            features: nia_target::CpuFeatures::baseline(target).bits(),
            minimum_os: target
                .minimum_os_version()
                .map(|version| version.to_string()),
            runtime: "bare".into(),
            activation,
        }
    }

    fn validate(&self, target: TargetConfig) -> Result<(), String> {
        let expected = Self::baseline(target, self.activation);
        let field = if self.cpu != expected.cpu {
            "CPU"
        } else if self.features != expected.features {
            "CPU features"
        } else if self.minimum_os != expected.minimum_os {
            "minimum OS"
        } else if self.runtime != expected.runtime {
            "runtime"
        } else {
            return Ok(());
        };
        Err(format!(
            "library execution contract {field} mismatch for {target}"
        ))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    epoch: u32,
    compiler: String,
    target: String,
    execution: ExecutionContract,
    interface: Interface,
    artifacts: ArtifactDigests,
    dependencies: Vec<NativeDependency>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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

#[derive(Debug, Clone)]
pub struct Library {
    pub interface: Interface,
    pub target: TargetConfig,
    linkage: Linkage,
    activation: bool,
    compiler: String,
}

/// A checked interface can be consumed before native artifacts are installed.
#[derive(Debug, Clone)]
pub struct Import {
    pub library: Library,
    artifacts: ArtifactDigests,
    dependencies: Vec<NativeDependency>,
    index_fingerprint: [u8; 32],
}

pub enum NativeLinkInput {
    Interface,
    Archive(PathBuf),
    Shared(PathBuf),
}

impl Import {
    /// Dependencies bundled in this package, in canonical alias order.
    pub fn dependencies(&self) -> &[NativeDependency] {
        &self.dependencies
    }

    /// Read the exact index accepted during resolution, even when the
    /// mapping used a filename other than the published default.
    pub fn verified_index(&self, path: &Path) -> Result<Vec<u8>, String> {
        let bytes = Record::Index.read(path)?;
        if blake3::hash(&bytes).as_bytes() != &self.index_fingerprint {
            return Err(format!(
                "library index changed after resolution: {} at {}",
                self.library.identity(),
                path.display()
            ));
        }
        Ok(bytes)
    }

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
                CompatibilityError::Activation => "library activation requirement changed".into(),
                CompatibilityError::InvalidRequirements(reason) => {
                    format!("invalid client library requirements: {reason}")
                }
                CompatibilityError::InvalidProviderContract(reason) => {
                    format!("invalid replacement library contract: {reason}")
                }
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

fn read_declaration(path: &Path) -> Result<String, String> {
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

    /// Returns the canonical ABI contract for this export, including its
    /// transitive nominal definitions and target-specific physical layouts.
    pub fn canonical_contract(&self) -> String {
        let parameters = self
            .parameters
            .iter()
            .map(Value::spelling)
            .collect::<Vec<_>>()
            .join(",");
        let result = self.result.spelling();
        let layouts = self
            .parameters
            .iter()
            .chain(std::iter::once(&self.result))
            .map(|value| value.layout_canonical().unwrap_or_else(|| "-".into()))
            .collect::<Vec<_>>()
            .join(",");
        let definitions = self
            .records()
            .map(|(name, body)| (name.to_owned(), body.to_owned()))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .map(|(name, body)| format!("|{name}{{{body}}}"))
            .collect::<String>();
        format!("({parameters})->{result}|layout={layouts}{definitions}")
    }
}

impl ExportEffects {
    fn validate(&self, parameter_count: usize) -> Result<(), String> {
        let lists = [
            &self.returned_value_parameters,
            &self.returned_error_parameters,
            &self.retained_parameters,
            &self.returned_value_captured_address_parameters,
            &self.returned_error_captured_address_parameters,
            &self.retained_captured_address_parameters,
        ];
        for indices in lists {
            if indices.len() > parameter_count
                || indices.windows(2).any(|pair| pair[0] >= pair[1])
                || indices.iter().any(|&index| {
                    usize::try_from(index).map_or(true, |index| index >= parameter_count)
                })
            {
                return Err("invalid or out-of-range export parameter effect".into());
            }
        }
        Ok(())
    }

    fn refines(&self, required: &Self) -> bool {
        [
            (
                &self.returned_value_parameters,
                &required.returned_value_parameters,
            ),
            (
                &self.returned_error_parameters,
                &required.returned_error_parameters,
            ),
            (&self.retained_parameters, &required.retained_parameters),
            (
                &self.returned_value_captured_address_parameters,
                &required.returned_value_captured_address_parameters,
            ),
            (
                &self.returned_error_captured_address_parameters,
                &required.returned_error_captured_address_parameters,
            ),
            (
                &self.retained_captured_address_parameters,
                &required.retained_captured_address_parameters,
            ),
        ]
        .into_iter()
        .all(|(provided, required)| {
            provided
                .iter()
                .all(|index| required.binary_search(index).is_ok())
        })
    }
}

impl ContractDifference {
    fn label(self) -> &'static str {
        match self {
            Self::Parameters => "parameters",
            Self::Result => "result",
            Self::Effects => "effects",
            Self::Layout => "layout",
            Self::NominalDefinitions => "nominal definitions",
        }
    }
}

impl Interface {
    /// Closed native exports referenced by the source-free template closure.
    pub fn template_native_library_calls(&self) -> BTreeSet<(String, String)> {
        template::native_library_calls(&self.templates, &self.traits)
    }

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
            export.effects.validate(export.parameters.len())?;
            for (index, value) in export.parameters.iter().enumerate() {
                value.validate_callbacks(target)?;
                value.validate_enum_tags(target).map_err(|reason| {
                    format!(
                        "invalid enum contract in `{}` parameter {}: {reason}",
                        export.name,
                        index + 1
                    )
                })?;
                if let Some(layout) = value.layout() {
                    layout.validate(0).map_err(|reason| {
                        format!(
                            "invalid physical layout in `{}` parameter {}: {reason}",
                            export.name,
                            index + 1
                        )
                    })?;
                    value
                        .ty
                        .validate_layout_for_target(layout, target)
                        .map_err(|reason| {
                            format!(
                                "inconsistent physical layout in `{}` parameter {}: {reason}",
                                export.name,
                                index + 1
                            )
                        })?;
                } else if value.ty.contains_enum() {
                    return Err(format!(
                        "enum type in `{}` parameter {} requires physical layout evidence",
                        export.name,
                        index + 1
                    ));
                }
                value.ty.validate_boundary().map_err(|reason| {
                    format!(
                        "unsupported library type in `{}` parameter {}: {reason}",
                        export.name,
                        index + 1
                    )
                })?;
            }
            export.result.validate_callbacks(target)?;
            export.result.validate_enum_tags(target).map_err(|reason| {
                format!(
                    "invalid enum contract in `{}` result: {reason}",
                    export.name
                )
            })?;
            if let Some(layout) = export.result.layout() {
                layout.validate(0).map_err(|reason| {
                    format!(
                        "invalid physical layout in `{}` result: {reason}",
                        export.name
                    )
                })?;
                export
                    .result
                    .ty
                    .validate_layout_for_target(layout, target)
                    .map_err(|reason| {
                        format!(
                            "inconsistent physical layout in `{}` result: {reason}",
                            export.name
                        )
                    })?;
            } else if export.result.ty.contains_enum() {
                return Err(format!(
                    "enum type in `{}` result requires physical layout evidence",
                    export.name
                ));
            }
            export.result.ty.validate_boundary().map_err(|reason| {
                format!(
                    "unsupported library type in `{}` result: {reason}",
                    export.name
                )
            })?;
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
        activation: bool,
    ) -> Result<Self, String> {
        if activation && linkage == Linkage::Interface {
            return Err("interface library cannot require activation".into());
        }
        interface.validate(target)?;
        if interface.exports.is_empty() != (linkage == Linkage::Interface) {
            return Err("interface linkage requires only templates, native linkage requires at least one export".into());
        }
        // Template calls use table indices. The producer orders roots before assigning slots.
        // Export selection order must not affect binding source or slot numbering.
        interface.exports.sort_by(|a, b| a.name.cmp(&b.name));
        let compiler = crate::compiler_image_digest()?.to_hex().to_string();
        Ok(Self {
            interface,
            target,
            linkage,
            activation,
            compiler,
        })
    }

    pub fn requires_activation(&self) -> bool {
        self.activation
    }

    pub fn declaration(
        path: &Path,
        target: TargetConfig,
        inherited_activation: bool,
        resolve: impl FnOnce(&Selection) -> Result<Interface, String>,
    ) -> Result<(Self, Option<Lifecycle>), String> {
        let selection: Selection = toml::from_str(&read_declaration(path)?)
            .map_err(|e| format!("invalid library declaration: {e}"))?;
        if !(1..=MAX_EXPORTS).contains(&(selection.exports.len() + selection.templates.len())) {
            return Err("invalid library export count".into());
        }
        selection.validate_lifecycle()?;
        let activation = selection.lifecycle.is_some()
            || (selection.linkage != Linkage::Interface && inherited_activation);
        let library = Self::new(resolve(&selection)?, target, selection.linkage, activation)?;
        Ok((library, selection.lifecycle))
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
            execution: ExecutionContract::baseline(self.target, self.activation),
            exports,
        })
    }

    /// Check a replacement against the roots recorded by an old client.
    ///
    /// This is intentionally scoped to the currently published closed-export
    /// contract. It applies the encoded callback direction rule and accepts
    /// only replacements whose analyzed parameter escape effects are subsets
    /// of the old client's recorded effects.
    pub fn check_requirements(
        &self,
        requirements: &ClientRequirements,
    ) -> Result<(), CompatibilityError> {
        self.interface
            .validate(self.target)
            .map_err(CompatibilityError::InvalidProviderContract)?;
        requirements
            .validate()
            .map_err(CompatibilityError::InvalidRequirements)?;
        if requirements.publisher != self.interface.publisher
            || requirements.name != self.interface.name
            || requirements.series != self.interface.series
            || requirements.epoch != nia_compat::PROTOCOL_EPOCH
            || requirements.target != self.target.name()
        {
            return Err(CompatibilityError::Identity);
        }
        if requirements.execution.activation != self.activation {
            return Err(CompatibilityError::Activation);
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
            let mut seen = BTreeSet::new();
            let parameters_compatible = required.parameters.len() == provided.parameters.len()
                && required.parameters.iter().zip(&provided.parameters).all(
                    |(old, replacement)| {
                        ValueType::compatible(
                            &old.ty,
                            &replacement.ty,
                            CompatibilityFlow::ProviderConsumes,
                            false,
                            &mut seen,
                        )
                    },
                );
            let result_compatible = ValueType::compatible(
                &required.result.ty,
                &provided.result.ty,
                CompatibilityFlow::ProviderProduces,
                false,
                &mut seen,
            );
            let required_definitions = required.records().collect::<BTreeMap<_, _>>();
            let provided_definitions = provided.records().collect::<BTreeMap<_, _>>();
            let layout_compatible = required
                .parameters
                .iter()
                .zip(&provided.parameters)
                .all(|(old, replacement)| old.layout == replacement.layout)
                && required.result.layout == provided.result.layout;
            let difference = if !parameters_compatible {
                ContractDifference::Parameters
            } else if !result_compatible {
                ContractDifference::Result
            } else if !provided.effects.refines(&required.effects) {
                ContractDifference::Effects
            } else if !layout_compatible {
                ContractDifference::Layout
            } else {
                ContractDifference::NominalDefinitions
            };
            if !parameters_compatible
                || !result_compatible
                || !provided.effects.refines(&required.effects)
                || !layout_compatible
                || provided_definitions != required_definitions
            {
                return Err(CompatibilityError::ContractChanged {
                    name: required.name.clone(),
                    difference,
                });
            }
        }
        Ok(())
    }

    pub fn artifact_paths(&self, root: &Path) -> ArtifactPaths {
        let name = self.symbol();
        match self.linkage {
            Linkage::Interface => ArtifactPaths::Interface,
            Linkage::Static => {
                let archive = match self.target.os() {
                    Os::Windows => root.join(format!("lib{name}.lib")),
                    Os::Linux | Os::Macos => root.join(format!("lib{name}.a")),
                };
                ArtifactPaths::Static { archive }
            }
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

    /// Check the direct records before staging any dependency artifacts.
    pub fn validate_dependencies(&self, dependencies: &[NativeDependency]) -> Result<(), String> {
        validate_native_dependencies(dependencies, self.target)?;
        validate_template_dependency_calls(&self.interface, dependencies)
    }

    /// Write the index last in an unpublished staging directory.
    pub fn seal(self, root: &Path) -> Result<(), String> {
        self.seal_with_dependencies(root, Vec::new())
    }

    /// Write a library index with its bundled source-free dependency edges.
    pub fn seal_with_dependencies(
        self,
        root: &Path,
        dependencies: Vec<NativeDependency>,
    ) -> Result<(), String> {
        self.validate_dependencies(&dependencies)?;
        let artifacts = self.artifact_paths(root).digests()?;
        let manifest = Manifest {
            epoch: nia_compat::PROTOCOL_EPOCH,
            compiler: self.compiler,
            target: self.target.name(),
            execution: ExecutionContract::baseline(self.target, self.activation),
            interface: self.interface,
            artifacts,
            dependencies,
        };
        let bytes = Record::Index.encode(&manifest)?;
        fs::write(root.join("interface.nialib"), bytes).map_err(|e| e.to_string())
    }

    pub fn open(path: &Path, target: TargetConfig) -> Result<Import, String> {
        let bytes = Record::Index.read(path)?;
        let m: Manifest = Record::Index.decode(&bytes)?;
        if m.epoch != nia_compat::PROTOCOL_EPOCH || m.target != target.name() {
            return Err(format!(
                "incompatible library epoch or target: {} {}",
                m.epoch, m.target
            ));
        }
        m.execution.validate(target)?;
        m.artifacts.validate(target)?;
        let lib = Self::new(
            m.interface,
            target,
            m.artifacts.linkage(),
            m.execution.activation,
        )?;
        lib.validate_dependencies(&m.dependencies)?;
        if lib.compiler != m.compiler {
            return Err("library requires the producing compiler build".into());
        }
        Ok(Import {
            library: lib,
            artifacts: m.artifacts,
            dependencies: m.dependencies,
            index_fingerprint: *blake3::hash(&bytes).as_bytes(),
        })
    }
}

fn validate_native_dependencies(
    dependencies: &[NativeDependency],
    target: TargetConfig,
) -> Result<(), String> {
    if dependencies.len() > MAX_LIBRARY_DEPENDENCIES {
        return Err(format!(
            "native library exceeds the direct dependency limit of {MAX_LIBRARY_DEPENDENCIES}"
        ));
    }
    if dependencies
        .windows(2)
        .any(|pair| pair[0].alias >= pair[1].alias)
    {
        return Err("invalid or duplicate native library dependency aliases".into());
    }
    for dependency in dependencies {
        dependency.validate(target)?;
    }
    Ok(())
}

fn validate_template_dependency_calls(
    interface: &Interface,
    dependencies: &[NativeDependency],
) -> Result<(), String> {
    for (identity, name) in interface.template_native_library_calls() {
        let dependency = dependencies
            .iter()
            .find(|dependency| dependency.identity == identity)
            .ok_or_else(|| {
                format!("template call to `{name}` has no recorded library dependency {identity}")
            })?;
        let requirements = dependency.requirements.as_ref().ok_or_else(|| {
            format!(
                "template call to `{name}` is missing its recorded native dependency requirement"
            )
        })?;
        if !requirements
            .exports
            .iter()
            .any(|export| export.name == name)
        {
            return Err(format!(
                "template call to `{name}` is missing its recorded native export requirement"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_native_calls_require_a_bundled_requirement_edge() {
        let provider = requirements_library();
        let identity = provider.identity();
        let ty = vec![template::Op::Primitive { ty: Scalar::I32 }];
        let interface = Interface {
            publisher: "example".into(),
            name: "wrapper".into(),
            series: "stable".into(),
            exports: vec![],
            templates: vec![Template {
                name: Some("apply".into()),
                binders: vec![template::Binder::Type],
                predicates: vec![],
                parameters: vec![ty.clone()],
                result: ty.clone(),
                body: vec![
                    template::Op::Argument { index: 0 },
                    template::Op::LibraryCall {
                        identity: identity.clone(),
                        name: "read".into(),
                        parameters: vec![ty.clone()],
                        result: ty,
                    },
                ],
            }],
            traits: vec![],
        };
        assert!(validate_template_dependency_calls(&interface, &[]).is_err());

        let dependency = NativeDependency {
            alias: "math".into(),
            index_path: format!(
                "dependencies/{}/interface.nialib",
                blake3::hash(identity.as_bytes()).to_hex()
            ),
            identity: identity.clone(),
            requirements: None,
        };
        assert!(validate_template_dependency_calls(&interface, &[dependency]).is_err());

        let dependency = NativeDependency {
            requirements: Some(provider.requirements(&["unrelated"]).unwrap()),
            alias: "math".into(),
            index_path: format!(
                "dependencies/{}/interface.nialib",
                blake3::hash(identity.as_bytes()).to_hex()
            ),
            identity,
        };
        assert!(validate_template_dependency_calls(&interface, &[dependency]).is_err());
    }

    #[test]
    fn value_records_require_one_bounded_complete_type() {
        use ValuePart::*;
        let int = || ValuePart::Scalar {
            ty: super::Scalar::I32,
        };
        let pair = Tuple { fields: 2 };
        let callback = Callback {
            parameters: 1,
            abi: CallbackAbi::Nia,
        };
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
            vec![ErrorUnion, int()],
            vec![Opaque],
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

        let c_callback = Value::try_from(vec![
            Callback {
                parameters: 2,
                abi: CallbackAbi::C,
            },
            int(),
            Pointer { is_mutable: true },
            Opaque,
            int(),
        ])
        .unwrap();
        assert_eq!(c_callback.spelling(), "&extern fun(i32, &mut opaque) i32");

        let fallible_callback = Value::try_from(vec![
            Callback {
                parameters: 1,
                abi: CallbackAbi::Nia,
            },
            int(),
            ErrorUnion,
            ValuePart::Scalar {
                ty: super::Scalar::U8,
            },
            int(),
        ])
        .unwrap();
        assert_eq!(fallible_callback.spelling(), "&fun(i32) u8!i32");
        let fallible = Value::try_from(vec![
            ErrorUnion,
            ValuePart::Scalar {
                ty: super::Scalar::U8,
            },
            int(),
        ])
        .unwrap();
        assert_eq!(fallible.spelling(), "u8!i32");
    }

    #[test]
    fn c_callbacks_require_c_compatible_parameter_and_result_types() {
        let target = TargetConfig::parse("x86_64-pc-windows-msvc").unwrap();
        let callback = |parameters: u32, parts: Vec<ValuePart>| {
            let mut all = vec![ValuePart::Callback {
                parameters,
                abi: CallbackAbi::C,
            }];
            all.extend(parts);
            Value::try_from(all).unwrap()
        };
        let valid = callback(
            2,
            vec![
                ValuePart::Scalar { ty: Scalar::I32 },
                ValuePart::Pointer { is_mutable: true },
                ValuePart::Opaque,
                ValuePart::Scalar { ty: Scalar::I32 },
            ],
        );
        assert_eq!(valid.validate_callbacks(target), Ok(()));

        let boolean = callback(
            1,
            vec![
                ValuePart::Scalar { ty: Scalar::Bool },
                ValuePart::Scalar { ty: Scalar::I32 },
            ],
        );
        assert!(
            boolean
                .validate_callbacks(target)
                .unwrap_err()
                .contains("C callback parameter type `bool`")
        );

        let error_union = callback(
            0,
            vec![
                ValuePart::ErrorUnion,
                ValuePart::Scalar { ty: Scalar::U8 },
                ValuePart::Scalar { ty: Scalar::I32 },
            ],
        );
        assert!(
            error_union
                .validate_callbacks(target)
                .unwrap_err()
                .contains("unsupported C callback result type `u8!i32`")
        );

        let i128 = callback(
            1,
            vec![
                ValuePart::Scalar { ty: Scalar::I128 },
                ValuePart::Tuple { fields: 0 },
            ],
        );
        assert!(i128.validate_callbacks(target).is_ok());
        let x86 = TargetConfig::parse("x86-unknown-linux").unwrap();
        assert!(i128.validate_callbacks(x86).is_err());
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
                            effects: ExportEffects::default(),
                        },
                        Export {
                            name: "count".into(),
                            parameters: vec![],
                            result: Value::try_from(vec![int]).unwrap(),
                            effects: ExportEffects::default(),
                        },
                    ],
                },
                target: TargetConfig::parse("x86_64-pc-windows-msvc").unwrap(),
                linkage: Linkage::Static,
                activation: false,
                compiler: "same".into(),
            };
            let exports = &library.interface.exports;
            (
                exports[0].canonical_contract(),
                exports[1].canonical_contract(),
            )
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
                    effects: ExportEffects::default(),
                },
                Export {
                    name: "movePoint".into(),
                    parameters: vec![x.clone()],
                    result: x,
                    effects: ExportEffects::default(),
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
                false,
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
            check(wide, ty, too_big.clone()).unwrap();
            assert!(check(narrow, ty, too_big.clone()).is_err(), "{too_big:?}");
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
result=[{kind="tuple", fields=2}, {kind="scalar", ty="i32"}, {kind="scalar", ty="i32"}]
effects={returned_value_parameters=[], returned_error_parameters=[], retained_parameters=[], returned_value_captured_address_parameters=[], returned_error_captured_address_parameters=[], retained_captured_address_parameters=[]}"#;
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
                        effects: ExportEffects::default(),
                    },
                    Export {
                        name: "unrelated".into(),
                        parameters: vec![],
                        result: i32_value(),
                        effects: ExportEffects::default(),
                    },
                ],
                templates: vec![],
                traits: vec![],
            },
            target: TargetConfig::host().unwrap(),
            linkage: Linkage::Shared,
            activation: false,
            compiler: crate::compiler_image_digest().unwrap().to_hex().to_string(),
        }
    }

    #[test]
    fn activation_is_a_required_client_and_query_contract() {
        let mut library = requirements_library();
        let plain = library.requirements(&["read"]).unwrap();
        let domain = query::domain(&library);
        library.activation = true;
        assert_ne!(domain, query::domain(&library));
        assert_eq!(
            library.check_requirements(&plain),
            Err(CompatibilityError::Activation)
        );
        let active = library.requirements(&["read"]).unwrap();
        let decoded =
            ClientRequirements::decode(&active.encode().unwrap(), library.target).unwrap();
        assert_eq!(library.check_requirements(&decoded), Ok(()));
        library.activation = false;
        assert_eq!(
            library.check_requirements(&decoded),
            Err(CompatibilityError::Activation)
        );
    }

    #[test]
    fn repeated_opens_share_only_the_running_compiler_digest() {
        let root = nia_test_support::test_dir("library-image-digest");
        let index = root.join("interface.nialib");
        let mut library = requirements_library();
        let target = library.target;
        library.linkage = Linkage::Static;
        let ArtifactPaths::Static { archive } = library.artifact_paths(&root) else {
            unreachable!()
        };
        fs::write(&archive, b"archive").unwrap();
        library.clone().seal(&root).unwrap();

        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..16 {
                        Library::open(&index, target).unwrap();
                    }
                });
            }
        });
        let reads = crate::compiler::IMAGE_READS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(reads, 1);
        assert_eq!(
            library.compiler,
            digest(&std::env::current_exe().unwrap()).unwrap()
        );

        let original = Library::open(&index, target).unwrap();
        original.verified_link_input(&root).unwrap();
        fs::write(&archive, b"changed").unwrap();
        assert!(original.verified_link_input(&root).is_err());

        library.compiler = "0".repeat(64);
        library.seal(&root).unwrap();
        assert!(matches!(
            Library::open(&index, target),
            Err(error) if error.contains("producing compiler build")
        ));
    }

    #[test]
    fn dependency_checks_preserve_the_exact_callable_records() {
        let library = requirements_library();
        let exports = &library.interface.exports;
        let table = query::Query::new(&library, &exports[..1]).unwrap();
        let mut expected = table.request().to_vec();
        expected[12..16].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            query::Query::dependency_request(&library, &exports[..1]).unwrap(),
            expected
        );
        assert!(query::Query::dependency_request(&library, &[]).is_err());
        let mut reversed = exports.clone();
        reversed.reverse();
        assert!(query::Query::dependency_request(&library, &reversed).is_err());
    }

    #[test]
    fn static_archives_and_shared_import_libraries_use_distinct_target_paths() {
        let mut library = requirements_library();
        let root = Path::new("dist");
        let symbol = library.symbol();
        library.linkage = Linkage::Static;
        for (target_name, expected) in [
            ("x86_64-unknown-linux", format!("lib{symbol}.a")),
            ("x86_64-pc-windows-msvc", format!("lib{symbol}.lib")),
            ("x86_64-apple-macos", format!("lib{symbol}.a")),
        ] {
            library.target = TargetConfig::parse(target_name).unwrap();
            let ArtifactPaths::Static { archive } = library.artifact_paths(root) else {
                panic!("static linkage must select an archive path");
            };
            assert_eq!(archive, root.join(expected));
        }

        library.linkage = Linkage::Shared;
        library.target = TargetConfig::parse("x86_64-pc-windows-msvc").unwrap();
        let ArtifactPaths::Shared {
            image,
            imports: Some(imports),
        } = library.artifact_paths(root)
        else {
            panic!("Windows shared linkage must select an image and import library");
        };
        assert_eq!(image, root.join(format!("{symbol}.dll")));
        assert_eq!(imports, root.join(format!("{symbol}.lib")));
        assert_ne!(root.join(format!("lib{symbol}.lib")), imports);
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
    fn client_requirements_accept_only_effect_refinements() {
        let mut old = requirements_library();
        old.interface.exports[0].effects = ExportEffects {
            returned_value_parameters: vec![0],
            returned_error_parameters: vec![0],
            retained_parameters: vec![0],
            returned_value_captured_address_parameters: vec![0],
            returned_error_captured_address_parameters: vec![0],
            retained_captured_address_parameters: vec![0],
        };
        let requirements = old.requirements(&["read"]).unwrap();
        let replacement = requirements_library();
        assert_eq!(replacement.check_requirements(&requirements), Ok(()));

        let add_effects: [fn(&mut ExportEffects); 6] = [
            |effects| effects.returned_value_parameters = vec![0],
            |effects| effects.returned_error_parameters = vec![0],
            |effects| effects.retained_parameters = vec![0],
            |effects| effects.returned_value_captured_address_parameters = vec![0],
            |effects| effects.returned_error_captured_address_parameters = vec![0],
            |effects| effects.retained_captured_address_parameters = vec![0],
        ];
        let no_effects_requirements = requirements_library().requirements(&["read"]).unwrap();
        for add_effect in add_effects {
            let mut replacement = requirements_library();
            add_effect(&mut replacement.interface.exports[0].effects);
            assert!(matches!(
                replacement.check_requirements(&no_effects_requirements),
                Err(CompatibilityError::ContractChanged {
                    difference: ContractDifference::Effects,
                    ..
                })
            ));
        }
    }

    #[test]
    fn client_requirements_reject_physical_layout_changes() {
        let scalar = || {
            Value::try_from_parts_with_layout(
                vec![ValuePart::Scalar { ty: Scalar::I32 }],
                LayoutNode {
                    size: 4,
                    align: 4,
                    fields: vec![],
                    tag: None,
                    payload_offset: None,
                    variants: vec![],
                },
            )
            .unwrap()
        };
        let tuple = |offset| {
            Value::try_from_parts_with_layout(
                vec![
                    ValuePart::Tuple { fields: 2 },
                    ValuePart::Scalar { ty: Scalar::I32 },
                    ValuePart::Scalar { ty: Scalar::I32 },
                ],
                LayoutNode {
                    size: offset + 4,
                    align: 4,
                    fields: vec![
                        LayoutField {
                            name: "0".into(),
                            offset: 0,
                            layout: LayoutNode {
                                size: 4,
                                align: 4,
                                fields: vec![],
                                tag: None,
                                payload_offset: None,
                                variants: vec![],
                            },
                        },
                        LayoutField {
                            name: "1".into(),
                            offset,
                            layout: LayoutNode {
                                size: 4,
                                align: 4,
                                fields: vec![],
                                tag: None,
                                payload_offset: None,
                                variants: vec![],
                            },
                        },
                    ],
                    tag: None,
                    payload_offset: None,
                    variants: vec![],
                },
            )
            .unwrap()
        };
        let mut old = requirements_library();
        old.interface.exports[0].parameters = vec![scalar()];
        old.interface.exports[0].result = tuple(4);
        let requirements = old.requirements(&["read"]).unwrap();

        let mut changed_scalar = requirements_library();
        changed_scalar.interface.exports[0].parameters = vec![
            Value::try_from_parts_with_layout(
                vec![ValuePart::Scalar { ty: Scalar::I32 }],
                LayoutNode {
                    size: 8,
                    align: 8,
                    fields: vec![],
                    tag: None,
                    payload_offset: None,
                    variants: vec![],
                },
            )
            .unwrap(),
        ];
        changed_scalar.interface.exports[0].result = tuple(4);
        assert!(matches!(
            changed_scalar.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                difference: ContractDifference::Layout,
                ..
            })
        ));

        let mut changed_tuple = requirements_library();
        changed_tuple.interface.exports[0].parameters = vec![scalar()];
        changed_tuple.interface.exports[0].result = tuple(8);
        assert!(matches!(
            changed_tuple.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                difference: ContractDifference::Layout,
                ..
            })
        ));
    }

    #[test]
    fn client_requirements_reject_changed_enum_tags_and_layouts() {
        let enum_value = |tag: u64, size: u64, align: u64| {
            let tag = EnumTag {
                negative: false,
                high: 0,
                low: tag,
            };
            Value::try_from_parts_with_layout(
                vec![ValuePart::Enum {
                    name: "State".into(),
                    backing: Scalar::U8,
                    variants: vec![EnumVariant {
                        name: "Ready".into(),
                        tag,
                        payload: EnumPayload::Unit,
                    }],
                }],
                LayoutNode {
                    size,
                    align,
                    fields: Vec::new(),
                    tag: Some(Box::new(LayoutNode {
                        size: 1,
                        align: 1,
                        fields: Vec::new(),
                        tag: None,
                        payload_offset: None,
                        variants: Vec::new(),
                    })),
                    payload_offset: None,
                    variants: vec![LayoutVariant {
                        name: "Ready".into(),
                        tag,
                        payload: LayoutNode {
                            size: 0,
                            align: 1,
                            fields: Vec::new(),
                            tag: None,
                            payload_offset: None,
                            variants: Vec::new(),
                        },
                        fields: Vec::new(),
                    }],
                },
            )
            .unwrap()
        };
        let mut old = requirements_library();
        old.interface.exports[0].parameters = vec![enum_value(3, 1, 1)];
        let requirements = old.requirements(&["read"]).unwrap();

        let mut changed_tag = requirements_library();
        changed_tag.interface.exports[0].parameters = vec![enum_value(4, 1, 1)];
        assert_eq!(
            changed_tag.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                name: "read".into(),
                difference: ContractDifference::Parameters,
            })
        );

        let mut changed_layout = requirements_library();
        changed_layout.interface.exports[0].parameters = vec![enum_value(3, 2, 2)];
        assert_eq!(
            changed_layout.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                name: "read".into(),
                difference: ContractDifference::Layout,
            })
        );
    }

    #[test]
    fn malformed_layout_evidence_is_rejected_before_publication() {
        let overlapping = LayoutNode {
            size: 8,
            align: 4,
            fields: vec![
                LayoutField {
                    name: "0".into(),
                    offset: 0,
                    layout: LayoutNode {
                        size: 4,
                        align: 4,
                        fields: vec![],
                        tag: None,
                        payload_offset: None,
                        variants: vec![],
                    },
                },
                LayoutField {
                    name: "1".into(),
                    offset: 2,
                    layout: LayoutNode {
                        size: 4,
                        align: 2,
                        fields: vec![],
                        tag: None,
                        payload_offset: None,
                        variants: vec![],
                    },
                },
            ],
            tag: None,
            payload_offset: None,
            variants: vec![],
        };
        assert!(
            Value::try_from_parts_with_layout(
                vec![
                    ValuePart::Tuple { fields: 2 },
                    ValuePart::Scalar { ty: Scalar::I32 },
                    ValuePart::Scalar { ty: Scalar::I32 }
                ],
                overlapping,
            )
            .is_err()
        );
    }

    #[test]
    fn enum_layout_evidence_requires_unique_tags_and_canonicalizes_payload() {
        let value = Value::try_from_parts_with_layout(
            vec![
                ValuePart::Enum {
                    name: "Event".into(),
                    backing: Scalar::U8,
                    variants: vec![
                        EnumVariant {
                            name: "Empty".into(),
                            tag: EnumTag {
                                negative: false,
                                high: 0,
                                low: 0,
                            },
                            payload: EnumPayload::Unit,
                        },
                        EnumVariant {
                            name: "Value".into(),
                            tag: EnumTag {
                                negative: false,
                                high: 0,
                                low: 1,
                            },
                            payload: EnumPayload::Tuple { fields: 1 },
                        },
                    ],
                },
                ValuePart::Scalar { ty: Scalar::I32 },
            ],
            LayoutNode {
                size: 8,
                align: 4,
                fields: vec![],
                tag: Some(Box::new(LayoutNode {
                    size: 1,
                    align: 1,
                    fields: vec![],
                    tag: None,
                    payload_offset: None,
                    variants: vec![],
                })),
                payload_offset: Some(4),
                variants: vec![
                    LayoutVariant {
                        name: "Empty".into(),
                        tag: EnumTag {
                            negative: false,
                            high: 0,
                            low: 0,
                        },
                        payload: LayoutNode {
                            size: 0,
                            align: 1,
                            fields: vec![],
                            tag: None,
                            payload_offset: None,
                            variants: vec![],
                        },
                        fields: vec![],
                    },
                    LayoutVariant {
                        name: "Value".into(),
                        tag: EnumTag {
                            negative: false,
                            high: 0,
                            low: 1,
                        },
                        payload: LayoutNode {
                            size: 4,
                            align: 4,
                            fields: vec![],
                            tag: None,
                            payload_offset: None,
                            variants: vec![],
                        },
                        fields: vec![LayoutField {
                            name: "0".into(),
                            offset: 0,
                            layout: LayoutNode {
                                size: 4,
                                align: 4,
                                fields: vec![],
                                tag: None,
                                payload_offset: None,
                                variants: vec![],
                            },
                        }],
                    },
                ],
            },
        )
        .unwrap();
        assert!(value.layout_canonical().unwrap().contains("tag=1:1[]@4"));

        let mut duplicate = value.layout.clone().unwrap();
        duplicate.variants[1].tag = duplicate.variants[0].tag;
        assert!(Value::try_from_parts_with_layout(value.parts[1..].to_vec(), duplicate,).is_err());
    }

    #[test]
    fn requirements_comparison_rejects_malformed_effect_sets() {
        let library = requirements_library();
        let mut requirements = library.requirements(&["read"]).unwrap();
        requirements.exports[0].effects.retained_parameters = vec![0, 0];
        assert!(matches!(
            library.check_requirements(&requirements),
            Err(CompatibilityError::InvalidRequirements(_))
        ));

        let requirements = library.requirements(&["read"]).unwrap();
        let mut invalid_provider = requirements_library();
        invalid_provider.interface.exports[0]
            .effects
            .retained_parameters = vec![0, 0];
        assert!(matches!(
            invalid_provider.check_requirements(&requirements),
            Err(CompatibilityError::InvalidProviderContract(_))
        ));
    }

    #[test]
    fn export_effect_records_are_required_and_well_formed() {
        let export_without_effects = r#"name = "read"
parameters = [[{ kind = "scalar", ty = "i32" }]]
result = [{ kind = "scalar", ty = "i32" }]"#;
        assert!(toml::from_str::<Export>(export_without_effects).is_err());
        assert!(toml::from_str::<ExportEffects>("").is_err());

        for indices in [vec![1], vec![0, 0], vec![1, 0]] {
            let effects = ExportEffects {
                retained_parameters: indices,
                ..ExportEffects::default()
            };
            assert!(effects.validate(1).is_err());
        }
        ExportEffects {
            retained_parameters: vec![0],
            ..ExportEffects::default()
        }
        .validate(1)
        .unwrap();
    }

    #[test]
    fn callback_abi_and_error_channel_are_part_of_the_requirement() {
        let callback = |abi, error| {
            let mut parts = vec![
                ValuePart::Callback { parameters: 1, abi },
                ValuePart::Scalar { ty: Scalar::I32 },
            ];
            if let Some(error) = error {
                parts.extend([
                    ValuePart::ErrorUnion,
                    ValuePart::Scalar { ty: error },
                    ValuePart::Scalar { ty: Scalar::I32 },
                ]);
            } else {
                parts.push(ValuePart::Scalar { ty: Scalar::I32 });
            }
            Value::try_from(parts).unwrap()
        };
        let mut old = requirements_library();
        old.interface.exports[0].parameters = vec![callback(CallbackAbi::Nia, None)];
        let requirements = old.requirements(&["read"]).unwrap();

        let mut changed = requirements_library();
        changed.interface.exports[0].parameters = vec![callback(CallbackAbi::C, None)];
        assert!(matches!(
            changed.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                difference: ContractDifference::Parameters,
                ..
            })
        ));

        changed.interface.exports[0].parameters =
            vec![callback(CallbackAbi::Nia, Some(Scalar::U8))];
        assert!(matches!(
            changed.check_requirements(&requirements),
            Err(CompatibilityError::ContractChanged {
                difference: ContractDifference::Parameters,
                ..
            })
        ));
    }

    #[test]
    fn callback_pointer_mutability_uses_the_reversed_call_direction() {
        let callback_parameter = |is_mutable| {
            Value::try_from(vec![
                ValuePart::Callback {
                    parameters: 1,
                    abi: CallbackAbi::Nia,
                },
                ValuePart::Pointer { is_mutable },
                ValuePart::Opaque,
                ValuePart::Scalar { ty: Scalar::I32 },
            ])
            .unwrap()
        };
        let mut old = requirements_library();
        old.interface.exports[0].parameters = vec![callback_parameter(false)];
        let requirements = old.requirements(&["read"]).unwrap();

        let mut replacement = requirements_library();
        replacement.interface.exports[0].parameters = vec![callback_parameter(true)];
        assert_eq!(replacement.check_requirements(&requirements), Ok(()));

        let mut incompatible = requirements_library();
        incompatible.interface.exports[0].parameters = vec![callback_parameter(false)];
        let reverse_requirements = {
            let mut old = requirements_library();
            old.interface.exports[0].parameters = vec![callback_parameter(true)];
            old.requirements(&["read"]).unwrap()
        };
        assert!(matches!(
            incompatible.check_requirements(&reverse_requirements),
            Err(CompatibilityError::ContractChanged {
                difference: ContractDifference::Parameters,
                ..
            })
        ));

        let callback_result = |is_mutable| {
            Value::try_from(vec![
                ValuePart::Callback {
                    parameters: 0,
                    abi: CallbackAbi::Nia,
                },
                ValuePart::Pointer { is_mutable },
                ValuePart::Opaque,
            ])
            .unwrap()
        };
        let mut old_result = requirements_library();
        old_result.interface.exports[0].parameters = vec![callback_parameter(false)];
        old_result.interface.exports[0].result = callback_result(false);
        let result_requirements = old_result.requirements(&["read"]).unwrap();

        let mut result_replacement = requirements_library();
        result_replacement.interface.exports[0].parameters = vec![callback_parameter(false)];
        result_replacement.interface.exports[0].result = callback_result(true);
        assert_eq!(
            result_replacement.check_requirements(&result_requirements),
            Ok(())
        );

        let mut result_incompatible = requirements_library();
        result_incompatible.interface.exports[0].parameters = vec![callback_parameter(false)];
        result_incompatible.interface.exports[0].result = callback_result(false);
        let reverse_result_requirements = {
            let mut old = requirements_library();
            old.interface.exports[0].parameters = vec![callback_parameter(false)];
            old.interface.exports[0].result = callback_result(true);
            old.requirements(&["read"]).unwrap()
        };
        assert!(matches!(
            result_incompatible.check_requirements(&reverse_result_requirements),
            Err(CompatibilityError::ContractChanged {
                difference: ContractDifference::Result,
                ..
            })
        ));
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
    fn enum_contract_checks_backing_range_and_semantic_layout_consistency() {
        let variant = |tag| EnumVariant {
            name: "Value".into(),
            tag,
            payload: EnumPayload::Unit,
        };
        let out_of_range = Value::try_from(vec![ValuePart::Enum {
            name: "Small".into(),
            backing: Scalar::I8,
            variants: vec![variant(EnumTag {
                negative: false,
                high: 0,
                low: 128,
            })],
        }])
        .unwrap();
        let interface = Interface {
            publisher: "acme".into(),
            name: "enums".into(),
            series: "stable".into(),
            exports: vec![Export {
                name: "read".into(),
                parameters: vec![out_of_range],
                result: Value::try_from(vec![ValuePart::Tuple { fields: 0 }]).unwrap(),
                effects: ExportEffects::default(),
            }],
            templates: Vec::new(),
            traits: Vec::new(),
        };
        let error = interface
            .validate(TargetConfig::host().unwrap())
            .unwrap_err();
        assert!(
            error.contains("not representable"),
            "unexpected error: {error}"
        );

        let tag = EnumTag {
            negative: false,
            high: 0,
            low: 0,
        };
        let mismatched = LayoutNode {
            size: 1,
            align: 1,
            fields: Vec::new(),
            tag: Some(Box::new(LayoutNode {
                size: 1,
                align: 1,
                fields: Vec::new(),
                tag: None,
                payload_offset: None,
                variants: Vec::new(),
            })),
            payload_offset: None,
            variants: vec![LayoutVariant {
                name: "Value".into(),
                tag: EnumTag { low: 1, ..tag },
                payload: LayoutNode {
                    size: 0,
                    align: 1,
                    fields: Vec::new(),
                    tag: None,
                    payload_offset: None,
                    variants: Vec::new(),
                },
                fields: Vec::new(),
            }],
        };
        assert!(
            Value::try_from_parts_with_layout(
                vec![ValuePart::Enum {
                    name: "Unit".into(),
                    backing: Scalar::U8,
                    variants: vec![variant(tag)],
                }],
                mismatched,
            )
            .unwrap_err()
            .contains("variant layout disagree")
        );

        let fieldless = Value::try_from_parts_with_layout(
            vec![ValuePart::Enum {
                name: "Unit".into(),
                backing: Scalar::U8,
                variants: vec![variant(tag)],
            }],
            LayoutNode {
                size: 1,
                align: 1,
                fields: Vec::new(),
                tag: Some(Box::new(LayoutNode {
                    size: 1,
                    align: 1,
                    fields: Vec::new(),
                    tag: None,
                    payload_offset: None,
                    variants: Vec::new(),
                })),
                payload_offset: None,
                variants: vec![LayoutVariant {
                    name: "Value".into(),
                    tag,
                    payload: LayoutNode {
                        size: 0,
                        align: 1,
                        fields: Vec::new(),
                        tag: None,
                        payload_offset: None,
                        variants: Vec::new(),
                    },
                    fields: Vec::new(),
                }],
            },
        )
        .unwrap();
        assert!(fieldless.layout_canonical().unwrap().contains("@-{"));
    }

    #[test]
    fn library_and_client_records_require_the_exact_target_execution_contract() {
        fn rewrite(bytes: &[u8], field: &str, value: toml::Value) -> Vec<u8> {
            let mut doc: toml::Value =
                toml::from_str(str::from_utf8(&bytes[40..]).unwrap()).unwrap();
            let table = doc.as_table_mut().unwrap();
            if field == "execution" {
                table.remove(field);
            } else if field == "activation" {
                table
                    .get_mut("execution")
                    .unwrap()
                    .as_table_mut()
                    .unwrap()
                    .remove(field);
            } else {
                table
                    .get_mut("execution")
                    .unwrap()
                    .as_table_mut()
                    .unwrap()
                    .insert(field.into(), value);
            }
            let payload = toml::to_string(&doc).unwrap();
            let mut result = bytes[..8].to_vec();
            result.extend_from_slice(blake3::hash(payload.as_bytes()).as_bytes());
            result.extend_from_slice(payload.as_bytes());
            result
        }

        let root = nia_test_support::test_dir("library-execution-contract");
        let path = root.join("interface.nialib");
        for target in nia_target::SUPPORTED_TARGETS {
            let mut library = requirements_library();
            library.target = target;
            library.linkage = Linkage::Static;
            let ArtifactPaths::Static { archive } = library.artifact_paths(&root) else {
                unreachable!()
            };
            fs::write(archive, b"archive").unwrap();
            let requirements = library.requirements(&["read"]).unwrap().encode().unwrap();
            library.seal(&root).unwrap();
            let index = fs::read(&path).unwrap();
            let import = Library::open(&path, target).unwrap();
            let client = ClientRequirements::decode(&requirements, target).unwrap();
            import.library.check_requirements(&client).unwrap();
            for (field, bad) in [
                ("execution", toml::Value::Boolean(false)),
                ("activation", toml::Value::Boolean(false)),
                ("cpu", toml::Value::String("native".into())),
                ("features", toml::Value::Integer(1 << 31)),
                ("minimum_os", toml::Value::String("99.0".into())),
                ("runtime", toml::Value::String("freestanding".into())),
            ] {
                fs::write(&path, rewrite(&index, field, bad.clone())).unwrap();
                let reason = Library::open(&path, target)
                    .expect_err("mismatched library execution contract");
                assert!(reason.contains("execution"), "{target} {field}: {reason}");
                let reason =
                    ClientRequirements::decode(&rewrite(&requirements, field, bad), target)
                        .unwrap_err();
                assert!(reason.contains("execution"), "{target} {field}: {reason}");
            }
        }
    }

    #[test]
    fn client_requirements_round_trip_and_reject_corruption() {
        let mut library = requirements_library();
        library.interface.exports[0]
            .effects
            .returned_value_parameters = vec![0];
        library.interface.exports[0].effects.retained_parameters = vec![0];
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
    fn client_requirements_decode_rejects_malformed_effect_records() {
        let library = requirements_library();
        let requirements = library.requirements(&["read"]).unwrap();
        let mut document: toml::Value =
            toml::from_str(&toml::to_string(&requirements).unwrap()).unwrap();
        let effects = document["exports"][0]["effects"].as_table_mut().unwrap();
        effects.insert(
            "retained_parameters".into(),
            toml::Value::Array(vec![toml::Value::Integer(0), toml::Value::Integer(0)]),
        );
        let payload = toml::to_string(&document).unwrap();
        let mut encoded = nia_compat::formats::LIBRARY_REQUIREMENTS.magic.to_vec();
        encoded.extend_from_slice(blake3::hash(payload.as_bytes()).as_bytes());
        encoded.extend_from_slice(payload.as_bytes());

        let error = ClientRequirements::decode(&encoded, library.target).unwrap_err();
        assert!(error.contains("invalid or out-of-range export parameter effect"));
    }

    #[test]
    fn client_requirements_sidecar_round_trip_gates_replacement() {
        let library = requirements_library();
        let requirements = library.requirements(&["read"]).unwrap();
        let target = library.target;
        let root = nia_test_support::test_dir("library-requirements");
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
    }

    #[test]
    fn native_dependency_records_round_trip_and_reject_unsafe_edges() {
        let target = TargetConfig::host().unwrap();
        let dependency = requirements_library();
        let requirements = dependency.requirements(&["read"]).unwrap();
        let edge = NativeDependency {
            alias: "frames".into(),
            identity: dependency.identity(),
            index_path: format!(
                "dependencies/{}/interface.nialib",
                blake3::hash(dependency.identity().as_bytes()).to_hex()
            ),
            requirements: Some(requirements.clone()),
        };
        edge.validate(target).unwrap();

        for path in [
            "../interface.nialib",
            "dependencies/../interface.nialib",
            "dependencies\\frames\\interface.nialib",
            "dependencies//frames/interface.nialib",
            "dependencies/frames/not-an-index.nialib",
        ] {
            let invalid = NativeDependency {
                index_path: path.into(),
                ..edge.clone()
            };
            assert!(invalid.validate(target).is_err(), "accepted {path}");
        }
        assert!(
            NativeDependency {
                alias: "bad/alias".into(),
                ..edge.clone()
            }
            .validate(target)
            .is_err()
        );
        assert!(
            NativeDependency {
                requirements: Some(ClientRequirements {
                    name: "different".into(),
                    ..requirements
                }),
                ..edge.clone()
            }
            .validate(target)
            .is_err()
        );

        let root = nia_test_support::test_dir("library-dependency-record");
        let mut parent = requirements_library();
        parent.linkage = Linkage::Shared;
        let ArtifactPaths::Shared { image, imports } = parent.artifact_paths(&root) else {
            unreachable!();
        };
        fs::write(image, b"image").unwrap();
        if let Some(imports) = imports {
            fs::write(imports, b"import library").unwrap();
        }
        parent
            .seal_with_dependencies(&root, vec![edge.clone()])
            .unwrap();
        let imported = Library::open(&root.join("interface.nialib"), target).unwrap();
        assert_eq!(imported.dependencies(), &[edge]);
    }

    #[test]
    fn sidecar_size_is_bounded_before_integrity_validation() {
        let root = nia_test_support::test_dir("library-record-limit");
        let path = root.join("limits.nialibrq");
        let target = TargetConfig::host().unwrap();
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_RECORD as u64 + 40).unwrap();
        let exact = ClientRequirements::read(&path, target).unwrap_err();
        assert!(exact.contains("integrity"), "{exact}");
        file.set_len(MAX_RECORD as u64 + 41).unwrap();
        let oversized = ClientRequirements::read(&path, target).unwrap_err();
        assert!(
            oversized.contains("size limit") && oversized.contains("limits.nialibrq"),
            "{oversized}"
        );
    }

    #[test]
    fn client_requirements_sidecar_rejects_truncated_data() {
        let library = requirements_library();
        let requirements = library.requirements(&["read"]).unwrap();
        let root = nia_test_support::test_dir("library-requirements-truncated");
        let sidecar = root.join("client.nialibrq");
        fs::write(&sidecar, &requirements.encode().unwrap()[..16]).unwrap();
        assert!(ClientRequirements::read(&sidecar, library.target).is_err());
    }
}
