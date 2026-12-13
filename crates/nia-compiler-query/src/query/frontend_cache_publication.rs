// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrontendCachePublication {
    Immediate,
    Deferred { replaced: bool },
}

#[derive(Default)]
pub(super) struct PendingFrontendCachePublications {
    round_sources: Option<Arc<FrontendProgramSources>>,
    functions: HashMap<GlobalDefId, PendingFunctionFacts>,
    type_resolutions: HashMap<
        (StableModuleKey, nia_item_tree::SignatureItemSet),
        PendingFrontendCacheProduct<TypeResolution>,
    >,
    type_lowerings: HashMap<
        (StableModuleKey, nia_item_tree::SignatureItemSet),
        PendingFrontendCacheProduct<TypeLowering>,
    >,
    item_signatures: HashMap<
        (StableModuleKey, nia_item_tree::SignatureItemSet),
        PendingFrontendCacheProduct<ItemSignatures>,
    >,
}

struct PendingFunctionFacts {
    key: nia_query::QueryFingerprint,
    bytes: Option<Vec<u8>>,
    replace: bool,
}

impl PendingFunctionFacts {
    fn publish(self, cache: &crate::signature_cache::PersistentSignatureCache) {
        if cache
            .publish_function_facts(self.key, self.bytes.as_deref(), self.replace)
            .is_err()
        {
            nia_timing::emit_counter("frontend.function_facts_write_errors", 1);
        } else if self.bytes.is_some() {
            nia_timing::emit_counter("frontend.function_facts_published", 1);
        }
    }
}

struct PendingFrontendCacheProduct<T> {
    program_sources: Arc<FrontendProgramSources>,
    source: FrontendProgramSource,
    value: Arc<T>,
}

impl CompilerContext {
    pub(super) fn stage_function_facts(
        &self,
        id: GlobalDefId,
        key: nia_query::QueryFingerprint,
        bytes: Option<Vec<u8>>,
        replace: bool,
    ) {
        let product = PendingFunctionFacts {
            key,
            bytes,
            replace,
        };
        if let Some(session) = self.frontend_cache_publications.lock().as_mut() {
            // A later failed or nonportable check supersedes any earlier candidate.
            if product.bytes.is_some() || replace {
                session.functions.insert(id, product);
            } else {
                session.functions.remove(&id);
            }
            return;
        }
        if let Some(cache) = self.signature_cache.as_deref() {
            product.publish(cache);
        }
    }

    pub(super) fn signature_program_sources(
        &self,
        db: &QueryDb<CompilerContext>,
    ) -> QueryResult<Option<Arc<FrontendProgramSources>>> {
        if self.signature_cache.is_none() {
            return Ok(None);
        }
        // Avoid adding a dependency on every source to each signature query.
        if let Some(session) = self.frontend_cache_publications.lock().as_ref() {
            return Ok(session.round_sources.clone());
        }
        Ok(db.get(FrontendProgramSourcesQuery)?.as_ref().clone())
    }

    pub(super) fn begin_frontend_cache_publications(&self) -> QueryResult<()> {
        let mut publications = self.frontend_cache_publications.lock();
        if publications.is_some() {
            return Err(QueryError::internal(
                "frontend cache publication session is already active",
            ));
        }
        *publications = Some(PendingFrontendCachePublications::default());
        Ok(())
    }

    pub(super) fn finish_frontend_cache_publications(&self) -> PendingFrontendCachePublications {
        self.frontend_cache_publications
            .lock()
            .take()
            .unwrap_or_default()
    }

    pub(super) fn defer_signature_type_resolution(
        &self,
        source: &FrontendProgramSource,
        set: nia_item_tree::SignatureItemSet,
        program_sources: &Arc<FrontendProgramSources>,
        value: Arc<TypeResolution>,
    ) -> FrontendCachePublication {
        let mut publications = self.frontend_cache_publications.lock();
        let Some(publications) = publications.as_mut() else {
            return FrontendCachePublication::Immediate;
        };
        let replaced = publications
            .type_resolutions
            .insert(
                (source.module.clone(), set),
                PendingFrontendCacheProduct {
                    program_sources: Arc::clone(program_sources),
                    source: source.clone(),
                    value,
                },
            )
            .is_some();
        FrontendCachePublication::Deferred { replaced }
    }

    pub(super) fn deferred_signature_type_resolution(
        &self,
        module: &StableModuleKey,
        set: nia_item_tree::SignatureItemSet,
        program_sources: crate::FrontendProgramSourceFingerprint,
    ) -> Option<Arc<TypeResolution>> {
        self.frontend_cache_publications
            .lock()
            .as_ref()?
            .type_resolutions
            .get(&(module.clone(), set))
            .filter(|product| product.source.signature_fingerprint == program_sources)
            .map(|product| Arc::clone(&product.value))
    }

    pub(super) fn defer_signature_type_lowering(
        &self,
        source: &FrontendProgramSource,
        set: nia_item_tree::SignatureItemSet,
        program_sources: &Arc<FrontendProgramSources>,
        value: Arc<TypeLowering>,
    ) -> FrontendCachePublication {
        let mut publications = self.frontend_cache_publications.lock();
        let Some(publications) = publications.as_mut() else {
            return FrontendCachePublication::Immediate;
        };
        let replaced = publications
            .type_lowerings
            .insert(
                (source.module.clone(), set),
                PendingFrontendCacheProduct {
                    program_sources: Arc::clone(program_sources),
                    source: source.clone(),
                    value,
                },
            )
            .is_some();
        FrontendCachePublication::Deferred { replaced }
    }

    pub(super) fn deferred_signature_type_lowering(
        &self,
        module: &StableModuleKey,
        set: nia_item_tree::SignatureItemSet,
        program_sources: crate::FrontendProgramSourceFingerprint,
    ) -> Option<Arc<TypeLowering>> {
        self.frontend_cache_publications
            .lock()
            .as_ref()?
            .type_lowerings
            .get(&(module.clone(), set))
            .filter(|product| product.source.signature_fingerprint == program_sources)
            .map(|product| Arc::clone(&product.value))
    }

    pub(super) fn defer_signature_item_signatures(
        &self,
        source: &FrontendProgramSource,
        set: nia_item_tree::SignatureItemSet,
        program_sources: &Arc<FrontendProgramSources>,
        value: Arc<ItemSignatures>,
    ) -> FrontendCachePublication {
        let mut publications = self.frontend_cache_publications.lock();
        let Some(publications) = publications.as_mut() else {
            return FrontendCachePublication::Immediate;
        };
        let replaced = publications
            .item_signatures
            .insert(
                (source.module.clone(), set),
                PendingFrontendCacheProduct {
                    program_sources: Arc::clone(program_sources),
                    source: source.clone(),
                    value,
                },
            )
            .is_some();
        FrontendCachePublication::Deferred { replaced }
    }

    pub(super) fn deferred_signature_item_signatures(
        &self,
        module: &StableModuleKey,
        set: nia_item_tree::SignatureItemSet,
        program_sources: crate::FrontendProgramSourceFingerprint,
    ) -> Option<Arc<ItemSignatures>> {
        self.frontend_cache_publications
            .lock()
            .as_ref()?
            .item_signatures
            .get(&(module.clone(), set))
            .filter(|product| product.source.signature_fingerprint == program_sources)
            .map(|product| Arc::clone(&product.value))
    }
}

impl CompilerDatabase {
    pub(super) fn refresh_frontend_program_sources_snapshot(&self) -> QueryResult<()> {
        let context = self.db.context();
        if context.signature_cache.is_some() {
            let current = self.db.get(FrontendProgramSourcesQuery)?;
            if let Some(session) = context.frontend_cache_publications.lock().as_mut() {
                // Missing inputs invalidate the previous round's snapshot too.
                session.round_sources = current.as_ref().clone();
            }
        }
        Ok(())
    }

    pub(super) fn flush_frontend_cache_publications(
        &self,
        publications: PendingFrontendCachePublications,
    ) -> QueryResult<()> {
        let context = self.db.context();
        if context.signature_cache.is_none() {
            return Ok(());
        }
        let PendingFrontendCachePublications {
            round_sources,
            functions,
            type_resolutions,
            type_lowerings,
            item_signatures,
        } = publications;
        if let (Some(sources), Some(cache)) = (round_sources, context.signature_cache.as_deref()) {
            let environment = function_facts_inputs(
                context.frontend_cache_namespace(),
                &context.provider_fact_worklist()?,
            );
            for (id, pending) in functions {
                let Some(source) = sources.by_module.get(&id.module_id) else {
                    continue;
                };
                let key = crate::signature_cache::function_facts::key(
                    environment,
                    &source.module,
                    source.signature_fingerprint,
                    id.def_id,
                );
                if pending.key == key {
                    pending.publish(cache);
                }
            }
        }
        let products = type_resolutions
            .into_iter()
            .map(|(key, product)| (key, PendingSignatureProduct::Resolution(product)))
            .chain(
                type_lowerings
                    .into_iter()
                    .map(|(key, product)| (key, PendingSignatureProduct::Lowering(product))),
            )
            .chain(
                item_signatures
                    .into_iter()
                    .map(|(key, product)| (key, PendingSignatureProduct::Signatures(product))),
            );
        // Each product carries the graph and module IDs it was computed with.
        // Settlement can retain a valid query across graph growth. Publish it
        // for its original inputs, never under a later round's key.
        // Use the compilation's bounded executor to share the process budget.
        self.query_session().run_tasks_bounded(
            products.map(|((_, set), product)| {
                let database = self.clone();
                move || {
                    database.publish_signature_product(set, product);
                    Ok(())
                }
            }),
            4,
        )?;
        Ok(())
    }

    fn publish_signature_product(
        &self,
        set: nia_item_tree::SignatureItemSet,
        product: PendingSignatureProduct,
    ) {
        let context = self.db.context();
        let Some(cache) = context.signature_cache.as_ref() else {
            return;
        };
        let namespace = context.frontend_cache_namespace();
        let symbols = context.symbols();
        match product {
            PendingSignatureProduct::Resolution(product) => {
                let source = &product.source;
                let module = &source.module;
                let fingerprint = source.signature_fingerprint;
                nia_timing::emit_counter(
                    "frontend.signature_type_resolution_reuse_publish_attempts",
                    1,
                );
                let publication = cache.publish_type_resolution(
                    crate::signature_cache::SignatureTypeResolutionIdentity {
                        key: crate::FrontendSignatureTypeResolutionCacheKey::new(
                            namespace,
                            module,
                            set,
                            fingerprint,
                        ),
                        namespace,
                        module,
                        set,
                        program_sources: fingerprint,
                        source_version: source.version,
                        source_len: source.len,
                    },
                    &product.value,
                    &product.program_sources.path_by_module,
                    &symbols,
                    false,
                );
                emit_frontend_cache_publication_result(
                    publication,
                    "frontend.signature_type_resolution_reuse_publish_successes",
                    "frontend.signature_type_resolution_reuse_publish_errors",
                );
            }
            PendingSignatureProduct::Lowering(product) => {
                let source = &product.source;
                let module = &source.module;
                let fingerprint = source.signature_fingerprint;
                nia_timing::emit_counter(
                    "frontend.signature_type_lowering_reuse_publish_attempts",
                    1,
                );
                let publication = cache.publish_type_lowering(
                    crate::signature_cache::SignatureTypeLoweringIdentity {
                        key: crate::FrontendSignatureTypeLoweringCacheKey::new(
                            namespace,
                            module,
                            set,
                            fingerprint,
                        ),
                        namespace,
                        module,
                        set,
                        program_sources: fingerprint,
                        source_version: source.version,
                        source_len: source.len,
                    },
                    &product.value,
                    &product.program_sources.path_by_module,
                    &symbols,
                    context.type_store(),
                    false,
                );
                emit_frontend_cache_publication_result(
                    publication,
                    "frontend.signature_type_lowering_reuse_publish_successes",
                    "frontend.signature_type_lowering_reuse_publish_errors",
                );
            }
            PendingSignatureProduct::Signatures(product) => {
                let source = &product.source;
                let module = &source.module;
                let fingerprint = source.signature_fingerprint;
                nia_timing::emit_counter(
                    "frontend.signature_item_signatures_reuse_publish_attempts",
                    1,
                );
                let publication = cache.publish_item_signatures(
                    crate::signature_cache::SignatureItemSignaturesIdentity {
                        key: crate::FrontendSignatureItemSignaturesCacheKey::new(
                            namespace,
                            module,
                            set,
                            fingerprint,
                        ),
                        namespace,
                        module,
                        set,
                        program_sources: fingerprint,
                        source_len: source.len,
                    },
                    &product.value,
                    &product.program_sources.path_by_module,
                    &symbols,
                    context.type_store(),
                    false,
                );
                emit_frontend_cache_publication_result(
                    publication,
                    "frontend.signature_item_signatures_reuse_publish_successes",
                    "frontend.signature_item_signatures_reuse_publish_errors",
                );
            }
        }
    }
}

enum PendingSignatureProduct {
    Resolution(PendingFrontendCacheProduct<TypeResolution>),
    Lowering(PendingFrontendCacheProduct<TypeLowering>),
    Signatures(PendingFrontendCacheProduct<ItemSignatures>),
}

pub(super) fn emit_frontend_cache_publication_deferral(
    publication: FrontendCachePublication,
    deferred_counter: &'static str,
    replaced_counter: &'static str,
) -> bool {
    let FrontendCachePublication::Deferred { replaced } = publication else {
        return false;
    };
    nia_timing::emit_counter(deferred_counter, 1);
    if replaced {
        nia_timing::emit_counter(replaced_counter, 1);
    }
    true
}

pub(super) fn emit_frontend_cache_publication_result(
    publication: std::io::Result<()>,
    success_counter: &'static str,
    error_counter: &'static str,
) {
    nia_timing::emit_counter(
        if publication.is_ok() {
            success_counter
        } else {
            error_counter
        },
        1,
    );
}
