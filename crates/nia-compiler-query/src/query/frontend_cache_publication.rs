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

struct PendingFrontendCacheProduct<T> {
    program_sources: crate::FrontendProgramSourceFingerprint,
    value: Arc<T>,
}

impl CompilerContext {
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
        module: StableModuleKey,
        set: nia_item_tree::SignatureItemSet,
        program_sources: crate::FrontendProgramSourceFingerprint,
        value: Arc<TypeResolution>,
    ) -> FrontendCachePublication {
        let mut publications = self.frontend_cache_publications.lock();
        let Some(publications) = publications.as_mut() else {
            return FrontendCachePublication::Immediate;
        };
        let replaced = publications
            .type_resolutions
            .insert(
                (module, set),
                PendingFrontendCacheProduct {
                    program_sources,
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
            .filter(|product| product.program_sources == program_sources)
            .map(|product| Arc::clone(&product.value))
    }

    pub(super) fn defer_signature_type_lowering(
        &self,
        module: StableModuleKey,
        set: nia_item_tree::SignatureItemSet,
        program_sources: crate::FrontendProgramSourceFingerprint,
        value: Arc<TypeLowering>,
    ) -> FrontendCachePublication {
        let mut publications = self.frontend_cache_publications.lock();
        let Some(publications) = publications.as_mut() else {
            return FrontendCachePublication::Immediate;
        };
        let replaced = publications
            .type_lowerings
            .insert(
                (module, set),
                PendingFrontendCacheProduct {
                    program_sources,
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
            .filter(|product| product.program_sources == program_sources)
            .map(|product| Arc::clone(&product.value))
    }

    pub(super) fn defer_signature_item_signatures(
        &self,
        module: StableModuleKey,
        set: nia_item_tree::SignatureItemSet,
        program_sources: crate::FrontendProgramSourceFingerprint,
        value: Arc<ItemSignatures>,
    ) -> FrontendCachePublication {
        let mut publications = self.frontend_cache_publications.lock();
        let Some(publications) = publications.as_mut() else {
            return FrontendCachePublication::Immediate;
        };
        let replaced = publications
            .item_signatures
            .insert(
                (module, set),
                PendingFrontendCacheProduct {
                    program_sources,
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
            .filter(|product| product.program_sources == program_sources)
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
            round_sources: _,
            type_resolutions,
            type_lowerings,
            item_signatures,
        } = publications;
        if type_resolutions.is_empty() && type_lowerings.is_empty() && item_signatures.is_empty() {
            return Ok(());
        }
        // Settlement may expand the graph or encounter a missing source.
        // Publish only products whose inputs still match the final query.
        let sources = self.db.get(FrontendProgramSourcesQuery)?;
        let Some(program_sources) = sources.as_ref() else {
            nia_timing::emit_counter("frontend.signature_reuse_flush_errors", 1);
            return Ok(());
        };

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
        // Products have independent cache keys. Use the compilation's bounded
        // executor so sibling build actions share the same process budget.
        self.query_session().run_tasks_bounded(
            products.filter_map(|((module, set), product)| {
                let source = final_program_source(program_sources, &module)?;
                if !product.matches_program_sources(source.signature_fingerprint) {
                    return None;
                }
                let database = self.clone();
                let program_sources = Arc::clone(program_sources);
                Some(move || {
                    database.publish_final_signature_product(
                        &program_sources,
                        &module,
                        set,
                        product,
                    );
                    Ok(())
                })
            }),
            4,
        )?;
        Ok(())
    }

    fn publish_final_signature_product(
        &self,
        program_sources: &FrontendProgramSources,
        module: &StableModuleKey,
        set: nia_item_tree::SignatureItemSet,
        product: PendingSignatureProduct,
    ) {
        let context = self.db.context();
        let Some(cache) = context.signature_cache.as_ref() else {
            return;
        };
        let Some(source) = final_program_source(program_sources, module) else {
            nia_timing::emit_counter("frontend.signature_reuse_flush_errors", 1);
            return;
        };
        let namespace = context.frontend_cache_namespace();
        let symbols = context.symbols();
        let fingerprint = source.signature_fingerprint;
        match product {
            PendingSignatureProduct::Resolution(resolution) => {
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
                    &resolution.value,
                    &program_sources.path_by_module,
                    &symbols,
                    false,
                );
                emit_frontend_cache_publication_result(
                    publication,
                    "frontend.signature_type_resolution_reuse_publish_successes",
                    "frontend.signature_type_resolution_reuse_publish_errors",
                );
            }
            PendingSignatureProduct::Lowering(lowering) => {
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
                    &lowering.value,
                    &program_sources.path_by_module,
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
            PendingSignatureProduct::Signatures(signatures) => {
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
                    &signatures.value,
                    &program_sources.path_by_module,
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

impl PendingSignatureProduct {
    fn matches_program_sources(&self, sources: crate::FrontendProgramSourceFingerprint) -> bool {
        let (recorded, stale_counter) = match self {
            Self::Resolution(product) => (
                product.program_sources,
                "frontend.signature_type_resolution_reuse_publish_stale_skipped",
            ),
            Self::Lowering(product) => (
                product.program_sources,
                "frontend.signature_type_lowering_reuse_publish_stale_skipped",
            ),
            Self::Signatures(product) => (
                product.program_sources,
                "frontend.signature_item_signatures_reuse_publish_stale_skipped",
            ),
        };
        if recorded == sources {
            return true;
        }
        nia_timing::emit_counter(stale_counter, 1);
        false
    }
}

fn final_program_source<'a>(
    program_sources: &'a FrontendProgramSources,
    module: &StableModuleKey,
) -> Option<&'a FrontendProgramSource> {
    let module_id = program_sources
        .module_by_path
        .get(module.source_identity().normalized_path())?;
    program_sources.by_module.get(module_id)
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
