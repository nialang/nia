// SPDX-License-Identifier: GPL-3.0-or-later
//! Restore whole function products, including their owned provider demands.
//! The ordinary pass still owns module initialization, consts and lowering.
use super::*;
use crate::query::fingerprints::provider_demand_fingerprint;
use crate::signature_cache::{PersistentSignatureCache, SignatureCacheLoadError, function_facts};
use nia_query::QueryFingerprint;

type Restored = HashMap<GlobalDefId, function_facts::Record>;

pub(super) struct Environment {
    identity: QueryFingerprint,
    sources: Arc<crate::query::context::FrontendProgramSources>,
    providers: HashMap<QueryFingerprint, crate::ProviderDemand>,
}

impl Environment {
    pub(super) fn new(
        db: &QueryDb<CompilerContext>,
        snapshot: &crate::ProviderFactSnapshot,
    ) -> QueryResult<Option<Arc<Self>>> {
        let Some(sources) = db.context().signature_program_sources(db)? else {
            return Ok(None);
        };
        let providers: HashMap<_, _> = snapshot
            .demands()
            .iter()
            .map(|d| (provider_demand_fingerprint(d), d.clone()))
            .collect();
        if providers.len() != snapshot.demands().len() {
            return Ok(None);
        }
        let identity = crate::query::fingerprints::function_facts_inputs(
            db.context().frontend_cache_namespace(),
            snapshot,
        );
        Ok(Some(Arc::new(Self {
            identity,
            sources,
            providers,
        })))
    }
}

pub(super) struct Reuse<'a> {
    compiler: &'a CompilerContext,
    cache: &'a PersistentSignatureCache,
    environment: &'a Environment,
    source: &'a crate::query::context::FrontendProgramSource,
    context: function_facts::Context<'a>,
    // Checking a local static also populates module initialization products
    // outside FunctionSemanticFacts. Its enclosing body must run in this pass.
    static_owners: HashSet<nia_ids::DefId>,
    verify: bool,
}

impl<'a> Reuse<'a> {
    pub(super) fn new(
        ctx: &'a CompilerContext,
        environment: &'a Environment,
        module: ModuleId,
        inputs: &'a BodyCheckResolutionInputs,
        lowering: &'a nia_type_lower::TypeLowering,
        defs: &nia_defs::DefCollection,
    ) -> Option<Self> {
        let sources = &environment.sources;
        let source = sources.by_module.get(&module)?;
        let locals = &inputs.locals.node_local_defs;
        Some(Self {
            compiler: ctx,
            cache: ctx.signature_cache.as_deref()?,
            environment,
            source,
            static_owners: defs
                .defs
                .iter()
                .filter_map(|(_, d)| {
                    if d.kind == nia_defs::DefKind::Global {
                        d.parent
                    } else {
                        None
                    }
                })
                .collect(),
            context: function_facts::Context {
                module,
                version: source.version,
                lowering,
                len: source.len,
                paths: &sources.path_by_module,
                modules: &sources.module_by_path,
                types: ctx.type_store(),
                symbols: ctx.symbols(),
                nodes: inputs.semantic_uses.node_store(),
                locals,
                local_sites: locals.iter().map(|(key, id)| (*id, key)).collect(),
            },
            verify: ctx.verify_frontend_cache,
        })
    }

    fn key(&self, id: GlobalDefId) -> nia_query::QueryFingerprint {
        function_facts::key(
            self.environment.identity,
            &self.source.module,
            self.source.signature_fingerprint,
            id.def_id,
        )
    }

    pub(super) fn restore(
        &self,
        functions: &HashSet<GlobalDefId>,
        prior: &mut Option<Arc<HashSet<GlobalDefId>>>,
    ) -> QueryResult<Restored> {
        let mut restored = Restored::new();
        for &id in functions {
            if id.module_id != self.context.module
                || self.static_owners.contains(&id.def_id)
                || prior.as_deref().is_some_and(|ids| ids.contains(&id))
            {
                continue;
            }
            match self.cache.load_function_facts(self.key(id), &self.context) {
                Ok(Some(facts)) => {
                    if !facts
                        .demands
                        .iter()
                        .all(|key| self.environment.providers.contains_key(key))
                    {
                        continue;
                    }
                    if !self.verify {
                        Arc::make_mut(prior.get_or_insert_with(Default::default)).insert(id);
                    }
                    restored.insert(id, facts);
                }
                Ok(None) => {}
                Err(SignatureCacheLoadError::Io) => {
                    nia_timing::emit_counter("frontend.function_facts_read_errors", 1)
                }
                Err(SignatureCacheLoadError::Internal(error)) => return Err(error.into()),
            }
        }
        Ok(restored)
    }

    pub(super) fn finish(&self, body: &mut nia_body_check::BodyCheck, mut restored: Restored) {
        nia_timing::emit_counter(
            "frontend.function_facts_checked",
            body.checked_functions.len() as u64,
        );
        let mut grouped: HashMap<_, Vec<_>> = HashMap::new();
        let mut unowned = body.diagnostic_owners.len() != body.diagnostics.len();
        for (owner, diagnostic) in body.diagnostic_owners.iter().zip(body.diagnostics.iter()) {
            match owner {
                Some(id) if body.checked_functions.contains(id) => {
                    grouped.entry(*id).or_default().push(diagnostic.clone())
                }
                _ => unowned = true,
            }
        }
        for &id in &body.checked_functions {
            if id.module_id != self.context.module {
                continue;
            }
            let key = self.key(id);
            let mut demands: Vec<_> = body
                .provider_demands_by_function
                .get(&id)
                .into_iter()
                .flatten()
                .map(provider_demand_fingerprint)
                .collect();
            demands.sort_unstable();
            let diagnostics = grouped.remove(&id).unwrap_or_default();
            let candidate = body.facts.function_facts.get(&id).filter(|_| {
                !unowned
                    && !self.static_owners.contains(&id.def_id)
                    && body.internal_error.is_none()
                    && body.global_type_issues.is_empty()
                    && body.body_check_rejections.functions.contains(&id)
                        == nia_body_check::BodyCheck::rejects_execution(&diagnostics)
                    && body.body_check_rejections.initializers.is_empty()
                    && body.unowned_provider_demands.is_empty()
                    && demands
                        .iter()
                        .all(|d| self.environment.providers.contains_key(d))
            });
            let previous = restored.remove(&id);
            if candidate.is_none() {
                nia_timing::emit_counter("frontend.function_facts_ineligible", 1);
            }
            let bytes = candidate
                .and_then(|facts| self.context.encode(key, facts, &demands, &diagnostics).ok());
            if previous.as_ref().is_some_and(|r| {
                Some(&r.facts) == candidate
                    && r.demands == demands
                    && r.diagnostics == diagnostics
                    && bytes
                        .as_deref()
                        .is_some_and(|bytes| r.matches_encoding(bytes))
            }) {
                nia_timing::emit_counter("frontend.function_facts_verified", 1);
                continue;
            }
            if candidate.is_some() && bytes.is_none() {
                nia_timing::emit_counter("frontend.function_facts_unsupported", 1);
            }
            if previous.is_some() {
                nia_timing::emit_counter("frontend.function_facts_mismatch", 1);
            }
            self.compiler
                .stage_function_facts(id, key, bytes, previous.is_some());
        }
        if !self.verify && !restored.is_empty() {
            nia_timing::emit_counter("frontend.function_facts_reuse_hits", restored.len() as u64);
            body.checked_functions.extend(restored.keys().copied());
            let facts = &mut Arc::make_mut(&mut body.facts).function_facts;
            let mut restored: Vec<_> = restored.into_iter().collect();
            restored.sort_unstable_by_key(|(id, _)| id.def_id.0);
            for (id, record) in restored {
                if record.sites != 0 {
                    nia_timing::emit_counter(
                        "frontend.function_facts_const_sites",
                        record.sites as u64,
                    );
                }
                if record.terms != 0 {
                    nia_timing::emit_counter(
                        "frontend.function_facts_const_operations",
                        record.terms as u64,
                    );
                }
                if !record.diagnostics.is_empty() {
                    if nia_body_check::BodyCheck::rejects_execution(&record.diagnostics) {
                        body.body_check_rejections.functions.insert(id);
                    }
                    body.diagnostic_owners
                        .extend(std::iter::repeat_n(Some(id), record.diagnostics.len()));
                    Arc::make_mut(&mut body.diagnostics).extend(record.diagnostics);
                    nia_timing::emit_counter("frontend.function_facts_with_diagnostics", 1);
                }
                if !record.demands.is_empty() {
                    let demands: HashSet<_> = record
                        .demands
                        .iter()
                        .map(|key| self.environment.providers[key].clone())
                        .collect();
                    Arc::make_mut(&mut body.provider_demands).extend(demands.iter().cloned());
                    body.provider_demands_by_function.insert(id, demands);
                    nia_timing::emit_counter("frontend.function_facts_with_demands", 1);
                }
                if !record.facts.generic_instantiations.is_empty() {
                    nia_timing::emit_counter("frontend.function_facts_with_instances", 1);
                }
                if !record.facts.node_resolved_calls.is_empty() {
                    nia_timing::emit_counter("frontend.function_facts_with_calls", 1);
                }
                if !record.facts.trait_method_refs.is_empty() {
                    nia_timing::emit_counter("frontend.function_facts_with_traits", 1);
                }
                facts.insert(id, record.facts);
            }
        }
    }
}
