// SPDX-License-Identifier: GPL-3.0-or-later
//! Closed, relocatable native library interfaces. Only compiler-owned
//! spellings reach generated bindings. No paths are accepted from metadata.
use nia_compat::formats::LIBRARY_INTERFACE;
use nia_target::{Os, TargetConfig};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, io::Read, path::Path};

const MAX_RECORD: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub publisher: String,
    pub name: String,
    pub series: String,
    pub exports: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Interface {
    pub publisher: String,
    pub name: String,
    pub series: String,
    pub exports: Vec<Export>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Export {
    pub name: String,
    pub parameters: Vec<Value>,
    pub result: Value,
}

/// Closed value types with no caller-owned pointers or escaping state.
/// Tuple elements use the same representation as independent arguments.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Value {
    Scalar(Scalar),
    Tuple(Vec<Scalar>),
}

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
    pub fn spelling(&self) -> String {
        match self {
            Self::Scalar(ty) => ty.spelling().into(),
            Self::Tuple(fields) => format!(
                "({})",
                fields
                    .iter()
                    .map(|ty| ty.spelling())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    epoch: u32,
    compiler: String,
    target: String,
    interface: Interface,
    image: String,
    imports: Option<String>,
}

#[derive(Debug)]
pub struct Library {
    pub interface: Interface,
    pub target: TargetConfig,
    compiler: String,
}

/// A checked interface can be consumed before native artifacts are installed.
#[derive(Debug)]
pub struct Import {
    pub library: Library,
    image: String,
    imports: Option<String>,
}

impl Import {
    pub fn verified_link_input(&self, root: &Path) -> Result<std::path::PathBuf, String> {
        let (image, imports) = self.library.hashes(root)?;
        if image != self.image || imports != self.imports {
            return Err(format!(
                "library content mismatch: {}",
                self.library.identity()
            ));
        }
        Ok(root.join(self.library.link_input()))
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

impl Interface {
    fn validate(&self) -> Result<(), String> {
        if ![&self.publisher, &self.name, &self.series]
            .into_iter()
            .all(|s| identifier(s))
            || self.exports.is_empty()
            || self.exports.len() > 256
        {
            return Err("invalid library identity or export count".into());
        }
        let mut seen = BTreeSet::new();
        for export in &self.exports {
            if !identifier(&export.name)
                || export.name == "isCompatible"
                || export.name.starts_with("niaSlot")
                || export.name.starts_with("nia_query_")
                || !seen.insert(&export.name)
            {
                return Err(format!(
                    "invalid, reserved or duplicate library export {}",
                    export.name
                ));
            }
            if export.parameters.len() > 64
                || export.parameters.iter().chain([&export.result]).any(
                    |v| matches!(v,Value::Tuple(fields) if fields.len() == 1 || fields.len() > 64),
                )
            {
                return Err(format!("unsupported arity in {}", export.name));
            }
        }
        Ok(())
    }
}

impl Library {
    fn new(mut interface: Interface, target: TargetConfig) -> Result<Self, String> {
        interface.validate()?;
        // Export selection order must not affect binding source or slot numbering.
        interface.exports.sort_by(|a, b| a.name.cmp(&b.name));
        let compiler = digest(&std::env::current_exe().map_err(|e| e.to_string())?)?;
        Ok(Self {
            interface,
            target,
            compiler,
        })
    }

    pub fn declaration(
        path: &Path,
        target: TargetConfig,
        resolve: impl FnOnce(&[String]) -> Result<Vec<Export>, String>,
    ) -> Result<Self, String> {
        let selection: Selection = toml::from_str(&read(path)?)
            .map_err(|e| format!("invalid library declaration: {e}"))?;
        if selection.exports.is_empty() || selection.exports.len() > 256 {
            return Err("invalid library export count".into());
        }
        let exports = resolve(&selection.exports)?;
        Self::new(
            Interface {
                publisher: selection.publisher,
                name: selection.name,
                series: selection.series,
                exports,
            },
            target,
        )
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
            "nia_query_{}",
            blake3::hash(self.identity().as_bytes()).to_hex()
        )
    }

    pub fn contract(&self, export: &Export) -> String {
        let args = export
            .parameters
            .iter()
            .map(Value::spelling)
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{}:{}:{}:{}({})->{}",
            self.identity(),
            self.target.name(),
            self.compiler,
            export.name,
            args,
            export.result.spelling()
        )
    }

    pub fn image(&self) -> String {
        let name = self.symbol();
        match self.target.os() {
            Os::Windows => format!("{name}.dll"),
            Os::Linux => format!("lib{name}.so"),
            Os::Macos => format!("lib{name}.dylib"),
        }
    }

    pub fn link_input(&self) -> String {
        if self.target.os() == Os::Windows {
            format!("{}.lib", self.symbol())
        } else {
            self.image()
        }
    }

    fn hashes(&self, root: &Path) -> Result<(String, Option<String>), String> {
        let image = digest(&root.join(self.image()))?;
        let imports = (self.target.os() == Os::Windows)
            .then(|| digest(&root.join(self.link_input())))
            .transpose()?;
        Ok((image, imports))
    }

    /// Write the index last in an unpublished staging directory.
    pub fn seal(self, root: &Path) -> Result<(), String> {
        let (image, imports) = self.hashes(root)?;
        let manifest = Manifest {
            epoch: nia_compat::PROTOCOL_EPOCH,
            compiler: self.compiler,
            target: self.target.name(),
            interface: self.interface,
            image,
            imports,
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
        let lib = Self::new(m.interface, target)?;
        if lib.compiler != m.compiler {
            return Err("library requires the producing compiler build".into());
        }
        if m.imports.is_some() != (target.os() == Os::Windows)
            || std::iter::once(&m.image)
                .chain(&m.imports)
                .any(|hash| blake3::Hash::from_hex(hash).is_err())
        {
            return Err("invalid library artifact digests".into());
        }
        Ok(Import {
            library: lib,
            image: m.image,
            imports: m.imports,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn declarations_are_closed_and_unambiguous() {
        let text = r#"publisher="example"
name="frames"
series="stable"
[[exports]]
name="swap"
parameters=[["i32","i32"]]
result=["i32","i32"]"#;
        let mut spec: Interface = toml::from_str(text).unwrap();
        spec.validate().unwrap();
        spec.exports.push(spec.exports[0].clone());
        assert!(spec.validate().is_err());
        for invalid in ["&mut i32", "T", "usize) {}"] {
            assert!(toml::from_str::<Interface>(&text.replace("i32", invalid)).is_err());
        }
        assert!(
            toml::from_str::<Interface>(&text.replace("swap", "a/b"))
                .unwrap()
                .validate()
                .is_err()
        );
    }
}
