// SPDX-License-Identifier: GPL-3.0-or-later
//! Function facts. No session-local node, local, module or type ID is persisted.
mod adjustments;
mod dispatch;
use super::*;
use nia_ids::LocalId;
use nia_sema_ir::{
    BracketSuffixResolution as Bracket, BuiltinValue, FunctionSemanticFacts,
    FunctionSemanticFactsBuilder,
};

#[derive(Debug, PartialEq)]
pub(crate) struct Record {
    pub facts: FunctionSemanticFacts,
    pub demands: Vec<QueryFingerprint>,
    pub diagnostics: Vec<Diagnostic>,
    pub terms: usize,
    pub sites: usize,
    pub digest: [u64; 2],
}

pub(crate) struct Context<'a> {
    pub module: ModuleId,
    pub version: SourceVersion,
    pub lowering: &'a TypeLowering,
    pub len: usize,
    pub paths: &'a HashMap<ModuleId, String>,
    pub modules: &'a HashMap<String, ModuleId>,
    pub types: &'a TypeStore,
    pub symbols: SymbolTable,
    pub nodes: &'a nia_node_id::NodeStore,
    pub locals: &'a NodeMap<LocalId>,
    pub local_sites: HashMap<LocalId, VersionedNodeKey>,
}

const FUNCTION_FACTS_KEY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.function-facts.key");
const FUNCTION_FACTS_FORMAT: u64 = 2;
const FUNCTION_FACTS_ENTRY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.function-facts.entry");

pub(crate) fn key(
    environment: QueryFingerprint,
    module: &StableModuleKey,
    inputs: FrontendProgramSourceFingerprint,
    owner: DefId,
) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(FUNCTION_FACTS_KEY_DOMAIN);
    builder.write_u64(FUNCTION_FACTS_FORMAT);
    builder.write_fingerprint(environment);
    builder.write_str(module.source_identity().normalized_path());
    builder.write_fingerprint(QueryFingerprint::from_parts(inputs.parts()));
    builder.write_u64(owner.0);
    builder.finish()
}

fn checksum(key: QueryFingerprint, payload: &[u8]) -> QueryFingerprint {
    let mut builder = QueryFingerprintBuilder::new(FUNCTION_FACTS_ENTRY_DOMAIN);
    builder.write_fingerprint(key);
    builder.write_bytes(payload);
    builder.finish()
}

impl Record {
    // Semantic type equality deliberately ignores const operation locations.
    pub(crate) fn matches_encoding(&self, bytes: &[u8]) -> bool {
        bytes.last_chunk::<16>().is_some_and(|digest| {
            read_parts(&mut Cursor::new(digest.as_slice())) == Some(self.digest)
        })
    }
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "non-portable function facts")
}

impl Context<'_> {
    fn term_source(&self) -> TermSource<'_> {
        TermSource {
            module: self.module,
            len: self.len,
            syntax: Some((self.version, self.lowering)),
            terms: Default::default(),
            sites: Default::default(),
        }
    }

    pub(crate) fn encode(
        &self,
        key: QueryFingerprint,
        facts: &FunctionSemanticFacts,
        demands: &[QueryFingerprint],
        diagnostics: &[Diagnostic],
    ) -> io::Result<Vec<u8>> {
        if !module_local(diagnostics) {
            return Err(unsupported());
        }
        // Destructure exhaustively so each new semantic product must opt in.
        let FunctionSemanticFacts {
            local_types,
            global_value_uses,
            generic_instantiations,
            node_expr_types,
            node_bracket_suffix_resolutions,
            node_expr_adjustments,
            node_builtin_values,
            node_associated_const_projections,
            node_array_repeat_counts,
            node_pattern_values,
            node_omitted_variants,
            node_resolved_calls,
            node_function_references,
            trait_method_refs,
        } = facts;
        let source = self.term_source();
        let mut graph = TypeGraphEncoder {
            source: Some(&source),
            terms: 0,
            type_store: self.types,
            module_paths: self.paths,
            symbols: &self.symbols,
            indexes: HashMap::new(),
            visiting: HashSet::new(),
            nodes: Vec::new(),
        };
        let mut body = Vec::new();
        write_sorted_node_entries(
            &mut body,
            local_types.iter().map(|(local, ty)| {
                let node = self.local_sites.get(local).ok_or_else(unsupported)?;
                Ok((node.clone(), *ty))
            }),
            VersionedNodeKey::site,
            self.version.id,
            |out, ty| {
                write_type_index(out, graph.intern(ty)?);
                Ok(())
            },
        )?;
        self.write_map(&mut body, node_expr_types, |out, ty| {
            write_type_index(out, graph.intern(*ty)?);
            Ok(())
        })?;
        self.write_map(&mut body, node_bracket_suffix_resolutions, |out, value| {
            out.push(match value {
                Bracket::Index => 0,
                Bracket::GenericCall => 1,
                Bracket::TypePrefixInstantiation => 2,
            });
            Ok(())
        })?;
        self.write_map(&mut body, node_builtin_values, |out, value| {
            match value {
                BuiltinValue::Usize(n) => {
                    out.push(0);
                    write_u64(out, *n);
                }
                BuiltinValue::Int(n) => {
                    out.push(1);
                    write_bool(out, n.is_signed());
                    write_u128(out, n.bits());
                }
                BuiltinValue::Layout { builtin, ty } => {
                    out.push(2);
                    out.push(layout_builtin_tag(*builtin));
                    write_type_index(out, graph.intern(*ty)?);
                }
                BuiltinValue::FieldOffset { ty, field } => {
                    out.push(3);
                    write_type_index(out, graph.intern(*ty)?);
                    write_global_def(out, *field, self.paths)?;
                }
            }
            Ok(())
        })?;
        self.write_map(&mut body, node_array_repeat_counts, |out, len| {
            write_array_len(out, len, &mut graph)
        })?;
        self.write_map(&mut body, node_pattern_values, |out, n| {
            write_u128(out, *n as u128);
            Ok(())
        })?;
        write_global_def_set(&mut body, global_value_uses, self.paths)?;
        self.write_map(&mut body, node_omitted_variants, |out, id| {
            write_global_def(out, *id, self.paths)
        })?;
        self.write_map(&mut body, node_resolved_calls, |out, call| {
            dispatch::write_call(out, call, &mut graph)
        })?;
        self.write_map(&mut body, node_function_references, |out, r| {
            dispatch::write_reference(out, r, &mut graph)
        })?;
        self.write_map(&mut body, node_associated_const_projections, |out, p| {
            dispatch::write_projection(out, p, &mut graph)
        })?;
        write_u64(&mut body, generic_instantiations.len() as u64);
        for instance in generic_instantiations {
            dispatch::write_instance(&mut body, instance, &mut graph)?;
        }
        write_u64(&mut body, trait_method_refs.len() as u64);
        for reference in trait_method_refs {
            dispatch::write_trait_reference(&mut body, reference, &mut graph)?;
        }
        self.write_map(&mut body, node_expr_adjustments, |out, plan| {
            adjustments::write(out, plan, &mut graph)
        })?;
        let mut bytes = Vec::new();
        write_u64(&mut bytes, demands.len() as u64);
        for demand in demands {
            write_parts(&mut bytes, demand.parts());
        }
        write_length_prefixed(&mut bytes, |out| {
            if !diagnostics.is_empty() {
                out.extend_from_slice(
                    &encode_stable_diagnostic_bundle(diagnostics, self.len)
                        .map_err(|_| unsupported())?,
                );
            }
            Ok(())
        })?;
        write_type_graph(&mut bytes, graph.nodes);
        bytes.extend_from_slice(&body);
        let digest = checksum(key, &bytes);
        write_parts(&mut bytes, digest.parts());
        Ok(bytes)
    }

    fn write_map<T>(
        &self,
        out: &mut Vec<u8>,
        map: &NodeMap<T>,
        write: impl FnMut(&mut Vec<u8>, &T) -> io::Result<()>,
    ) -> io::Result<()> {
        write_sorted_node_entries(
            out,
            map.iter().map(|(node, value)| {
                if node.source_version() != self.version {
                    return Err(unsupported());
                }
                Ok((node, value))
            }),
            VersionedNodeKey::site,
            self.version.id,
            write,
        )
    }

    pub(super) fn decode(
        &self,
        key: QueryFingerprint,
        bytes: &[u8],
    ) -> nia_ice::IceResult<Option<Record>> {
        let Some(len) = bytes.len().checked_sub(16) else {
            return Ok(None);
        };
        let (payload, digest) = bytes.split_at(len);
        let expected = checksum(key, payload).parts();
        if read_parts(&mut Cursor::new(digest)) != Some(expected) {
            return Ok(None);
        }
        let mut cursor = Cursor::new(payload);
        let Some(demands) = read_demands(&mut cursor) else {
            return Ok(None);
        };
        let Some(diagnostics) = read_diagnostics(&mut cursor, self.len) else {
            return Ok(None);
        };
        let source = self.term_source();
        let Some(types) = read_type_graph(
            &mut cursor,
            payload.len(),
            self.modules,
            &self.symbols,
            self.types,
            self.module,
            Some(&source),
        )?
        else {
            return Ok(None);
        };
        let reader = ConstReader {
            types: &types,
            modules: self.modules,
            symbols: &self.symbols,
            source: Some(&source),
        };
        Ok(self.read_body(&mut cursor, reader).map(|facts| Record {
            terms: source.terms.get(),
            sites: source.sites.get(),
            digest: expected,
            facts,
            demands,
            diagnostics,
        }))
    }

    fn read_body(
        &self,
        cursor: &mut Cursor<&[u8]>,
        reader: ConstReader<'_>,
    ) -> Option<FunctionSemanticFacts> {
        let types = reader.types;
        let mut facts = FunctionSemanticFactsBuilder::default();
        for (node, ty) in self.read_map(cursor, |c| read_type_index(c, types))? {
            let local = *self.locals.get(&node)?;
            if facts.local_types.insert(local, ty).is_some() {
                return None;
            }
        }
        facts.node_expr_types = self.read_map(cursor, |c| read_type_index(c, types))?;
        facts.node_bracket_suffix_resolutions = self.read_map(cursor, |c| {
            Some(match read_u8(c)? {
                0 => Bracket::Index,
                1 => Bracket::GenericCall,
                2 => Bracket::TypePrefixInstantiation,
                _ => return None,
            })
        })?;
        facts.node_builtin_values = self.read_map(cursor, |c| {
            Some(match read_u8(c)? {
                0 => BuiltinValue::Usize(read_u64(c)?),
                1 => {
                    let signed = read_bool(c)?;
                    let n = read_u128(c)?;
                    BuiltinValue::Int(if signed {
                        IntConst::signed_bits(n)
                    } else {
                        IntConst::unsigned(n)
                    })
                }
                2 => BuiltinValue::Layout {
                    builtin: read_layout_builtin(c)?,
                    ty: read_type_index(c, types)?,
                },
                3 => BuiltinValue::FieldOffset {
                    ty: read_type_index(c, types)?,
                    field: read_global_def(c, self.modules)?,
                },
                _ => return None,
            })
        })?;
        facts.node_array_repeat_counts = self.read_map(cursor, |c| read_array_len(c, reader))?;
        facts.node_pattern_values = self.read_map(cursor, |c| Some(read_u128(c)? as i128))?;
        facts.global_value_uses = read_global_def_set(cursor, self.modules)?;
        facts.node_omitted_variants =
            self.read_map(cursor, |c| read_global_def(c, self.modules))?;
        facts.node_resolved_calls = self.read_map(cursor, |c| self.read_call(c, reader))?;
        facts.node_function_references =
            self.read_map(cursor, |c| self.read_reference(c, reader))?;
        facts.node_associated_const_projections =
            self.read_map(cursor, |c| self.read_projection(c, reader))?;
        for _ in 0..read_len(cursor, MAX_SEQUENCE_LEN)? {
            facts
                .generic_instantiations
                .push(self.read_instance(cursor, reader)?);
        }
        for _ in 0..read_len(cursor, MAX_SEQUENCE_LEN)? {
            facts
                .trait_method_refs
                .push(self.read_trait_reference(cursor, reader)?);
        }
        facts.node_expr_adjustments =
            self.read_map(cursor, |c| adjustments::read(c, types, self.types))?;
        (cursor.position() == cursor.get_ref().len() as u64).then(|| facts.finish(self.nodes))
    }

    fn read_map<T>(
        &self,
        cursor: &mut Cursor<&[u8]>,
        mut read: impl FnMut(&mut Cursor<&[u8]>) -> Option<T>,
    ) -> Option<nia_hash::FastHashMap<VersionedNodeKey, T>> {
        let mut map = nia_hash::FastHashMap::default();
        for bytes in read_entries(cursor, cursor.get_ref().len())? {
            let mut c = Cursor::new(bytes);
            let site = read_node_site(&mut c, self.version.id, self.len)?;
            let key = VersionedNodeKey {
                site,
                revision: self.version.revision,
            };
            let value = read(&mut c)?;
            if c.position() != bytes.len() as u64 || map.insert(key, value).is_some() {
                return None;
            }
        }
        Some(map)
    }
}

// Other source files can move locations without changing the declaration manifest.
fn module_local(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().all(|d| {
        d.source_path.is_none()
            && d.cause.is_none()
            && d.related.iter().all(|r| r.source_path.is_none())
    })
}

fn read_diagnostics(c: &mut Cursor<&[u8]>, source_len: usize) -> Option<Vec<Diagnostic>> {
    let len = read_len(c, MAX_ENTRY_BYTES)?;
    if len == 0 {
        return Some(Vec::new());
    }
    let start = usize::try_from(c.position()).ok()?;
    let end = start.checked_add(len)?;
    let diagnostics = decode_stable_diagnostic_bundle(c.get_ref().get(start..end)?, source_len)?;
    c.set_position(end as u64);
    module_local(&diagnostics).then_some(diagnostics)
}

fn read_demands(c: &mut Cursor<&[u8]>) -> Option<Vec<QueryFingerprint>> {
    let mut demands = Vec::new();
    for _ in 0..read_len(c, MAX_SEQUENCE_LEN)? {
        let key = QueryFingerprint::from_parts(read_parts(c)?);
        if demands.last().is_some_and(|previous| *previous >= key) {
            return None;
        }
        demands.push(key);
    }
    Some(demands)
}
