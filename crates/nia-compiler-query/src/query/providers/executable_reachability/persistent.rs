// SPDX-License-Identifier: GPL-3.0-or-later
//! Reuse only fact products with no outgoing demands or diagnostic ownership.
//! The ordinary pass still owns module initialization, consts and lowering.
use super::*;
use crate::signature_cache::{PersistentSignatureCache, SignatureCacheLoadError, function_facts};
use nia_sema_ir::FunctionSemanticFacts;

type Restored = HashMap<GlobalDefId, FunctionSemanticFacts>;

pub(super) struct Reuse<'a> {
    compiler: &'a CompilerContext,
    cache: &'a PersistentSignatureCache,
    environment: nia_query::QueryFingerprint,
    source: &'a crate::query::context::FrontendProgramSource,
    context: function_facts::Context<'a>,
    verify: bool,
}

impl<'a> Reuse<'a> {
    pub(super) fn new(
        ctx: &'a CompilerContext,
        environment: nia_query::QueryFingerprint,
        sources: &'a crate::query::context::FrontendProgramSources,
        module: ModuleId,
        inputs: &'a BodyCheckResolutionInputs,
    ) -> Option<Self> {
        let source = sources.by_module.get(&module)?;
        let locals = &inputs.locals.node_local_defs;
        Some(Self {
            compiler: ctx,
            cache: ctx.signature_cache.as_deref()?,
            environment,
            source,
            context: function_facts::Context {
                module,
                version: source.version,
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
            self.environment,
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
                || prior.as_deref().is_some_and(|ids| ids.contains(&id))
            {
                continue;
            }
            match self.cache.load_function_facts(self.key(id), &self.context) {
                Ok(Some(facts)) => {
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
        for &id in &body.checked_functions {
            if id.module_id != self.context.module {
                continue;
            }
            let key = self.key(id);
            let candidate = body.facts.function_facts.get(&id).filter(|_| {
                body.diagnostics.is_empty()
                    && body.global_type_issues.is_empty()
                    && !body.body_check_rejections.functions.contains(&id)
                    && body.body_check_rejections.initializers.is_empty()
                    && body.unowned_provider_demands.is_empty()
                    && body
                        .provider_demands_by_function
                        .get(&id)
                        .is_none_or(HashSet::is_empty)
            });
            let previous = restored.remove(&id);
            if previous.is_some() && previous.as_ref() == candidate {
                nia_timing::emit_counter("frontend.function_facts_verified", 1);
                continue;
            }
            let bytes = candidate.and_then(|facts| self.context.encode(key, facts).ok());
            if previous.is_some() {
                nia_timing::emit_counter("frontend.function_facts_mismatch", 1);
            }
            self.compiler
                .stage_function_facts(id, key, bytes, previous.is_some());
        }
        if !self.verify && !restored.is_empty() {
            nia_timing::emit_counter("frontend.function_facts_reuse_hits", restored.len() as u64);
            body.checked_functions.extend(restored.keys().copied());
            Arc::make_mut(&mut body.facts)
                .function_facts
                .extend(restored);
        }
    }
}
