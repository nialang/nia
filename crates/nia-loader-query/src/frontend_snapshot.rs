// SPDX-License-Identifier: GPL-3.0-or-later
//! Immutable source facts that can seed a separate loader query session.

use crate::facade_facts::ModuleFacadeFacts;
use crate::queries::{
    ModuleDeclarationsQuery, ModuleDeclarationsValue, ModuleFacadeFactsQuery, ParsedModuleQuery,
    ParsedModuleValue, ProviderSummaryQuery, SyntaxModuleQuery,
};
use crate::{LoaderContext, ModuleMap, SymbolTable};
use nia_provider_summary::ProviderSummary;
use nia_query::{QueryResult, QueryRetirement};
use nia_source::{SourceDatabase, SourceFile, SourceIdentity};
use nia_syntax::Parse;
use nia_target_config::ConditionContext;
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

/// Already computed frontend facts from another loader session.
#[derive(Clone, Default)]
pub struct SourceFrontendSnapshot {
    sources: HashMap<SourceIdentity, SourceFacts>,
    configuration: Option<FrontendConfiguration>,
    reuse_source_facts: bool,
    reuse_module_map_facts: bool,
    module_map_compatible: bool,
}

impl std::fmt::Debug for SourceFrontendSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceFrontendSnapshot")
            .field("sources", &self.sources.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct FrontendConfiguration {
    conditions: ConditionContext,
    module_map: ModuleMap,
    recover_declarations: bool,
    symbols: SymbolTable,
}

#[derive(Clone)]
pub(crate) struct SourceFacts {
    syntax: Arc<Parse>,
    pub(crate) parsed: Option<Weak<ParsedModuleValue>>,
    pub(crate) declarations: Option<Weak<ModuleDeclarationsValue>>,
    pub(crate) providers: Option<Arc<ProviderSummary>>,
    pub(crate) facade: Option<Weak<ModuleFacadeFacts>>,
}

impl SourceFacts {
    fn merge(&mut self, incoming: Self) {
        if self.syntax.tree.source() != incoming.syntax.tree.source() {
            return;
        }
        merge_weak(&mut self.parsed, incoming.parsed);
        if self.providers.is_none() {
            self.providers = incoming.providers;
        }
        merge_weak(&mut self.declarations, incoming.declarations);
        merge_weak(&mut self.facade, incoming.facade);
    }
}

fn merge_weak<T>(current: &mut Option<Weak<T>>, incoming: Option<Weak<T>>) {
    if current.as_ref().is_none_or(|fact| fact.upgrade().is_none()) {
        *current = incoming;
    }
}

impl SourceFrontendSnapshot {
    /// Combines source facts shared by multiple compilation sessions.
    ///
    /// Facts for entry-specific modules are discarded after combination.
    /// Compatible syntax and parsed products for modules shared by multiple
    /// entries remain available to isolated query sessions.
    pub fn combine_shared(snapshots: impl IntoIterator<Item = Self>) -> Option<Self> {
        let mut snapshots = snapshots.into_iter();
        let mut combined = snapshots.next()?;
        let mut shared_sources = combined
            .sources
            .keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let mut saw_other = false;
        for snapshot in snapshots {
            saw_other = true;
            shared_sources.retain(|identity| {
                combined
                    .sources
                    .get(identity)
                    .zip(snapshot.sources.get(identity))
                    .is_some_and(|(current, incoming)| {
                        current.syntax.tree.source() == incoming.syntax.tree.source()
                    })
            });
            combined.merge(snapshot);
        }
        if saw_other {
            combined
                .sources
                .retain(|identity, _| shared_sources.contains(identity));
        }
        Some(combined)
    }

    pub(crate) fn capture(
        retirement: &QueryRetirement<'_, LoaderContext>,
        context: &LoaderContext,
        sources: &SourceDatabase,
    ) -> QueryResult<Self> {
        let mut snapshot = Self {
            sources: HashMap::new(),
            configuration: Some(FrontendConfiguration {
                conditions: context.conditions(),
                module_map: context.module_map.clone(),
                recover_declarations: context.recover_declarations,
                symbols: context.symbols.clone(),
            }),
            reuse_source_facts: false,
            reuse_module_map_facts: false,
            module_map_compatible: true,
        };
        for file in sources.source_files() {
            let Some(parse) = retirement.cached(&SyntaxModuleQuery(file.version()))? else {
                continue;
            };
            let declarations = retirement
                .cached(&ModuleDeclarationsQuery(file.id))?
                // Diagnostic bundles belong to the original loader.
                .filter(|declarations| declarations.diagnostics.is_empty());
            let providers = retirement.cached(&ProviderSummaryQuery(file.id))?;
            let facade = retirement.cached(&ModuleFacadeFactsQuery(file.id))?;
            let parsed = retirement
                .cached(&ParsedModuleQuery(file.version()))?
                .filter(|parsed| {
                    parsed.read_error.is_none()
                        && parsed.semantic.parse_errors.is_empty()
                        && parsed.prune_diagnostics.is_empty()
                });
            snapshot.sources.insert(
                file.path.identity(),
                SourceFacts {
                    syntax: Arc::clone(&parse),
                    parsed: parsed.as_ref().map(Arc::downgrade),
                    declarations: declarations.as_ref().map(Arc::downgrade),
                    providers,
                    facade: facade.as_ref().map(Arc::downgrade),
                },
            );
        }
        Ok(snapshot)
    }

    pub(crate) fn bind(
        &mut self,
        conditions: ConditionContext,
        module_map: &ModuleMap,
        recover_declarations: bool,
        verify_frontend_cache: bool,
    ) -> Option<SymbolTable> {
        let compatible = self.configuration.take().filter(|configuration| {
            !verify_frontend_cache
                && configuration.conditions == conditions
                && configuration.recover_declarations == recover_declarations
        });
        self.reuse_source_facts = compatible.is_some();
        self.reuse_module_map_facts = self.module_map_compatible
            && compatible
                .as_ref()
                .is_some_and(|configuration| configuration.module_map == *module_map);
        // Reused facts contain stable symbol IDs whose names the receiver must
        // be able to resolve, including names in modules it has not parsed.
        compatible.map(|configuration| configuration.symbols)
    }

    pub(crate) fn syntax(&self, source: &SourceFile) -> Option<Arc<Parse>> {
        let facts = self.sources.get(&source.path.identity())?;
        Self::matching_syntax(facts, source)
    }

    pub(crate) fn matching_facts(&self, source: &SourceFile) -> Option<&SourceFacts> {
        let facts = self.sources.get(&source.path.identity())?;
        Self::matching_syntax(facts, source)?;
        Some(facts)
    }

    pub fn has_facts(&self) -> bool {
        self.reuse_source_facts && !self.sources.is_empty()
    }

    /// Merges source facts from another snapshot when their symbol and
    /// conditional-compilation contexts are compatible.
    ///
    /// Module-map-dependent facts are retained only when both snapshots use
    /// the same map. Source syntax and provider facts remain reusable across
    /// module maps.
    pub fn merge(&mut self, other: Self) {
        let Some(current_configuration) = &self.configuration else {
            *self = other;
            return;
        };
        let Some(other_configuration) = &other.configuration else {
            return;
        };
        if current_configuration.conditions != other_configuration.conditions
            || current_configuration.recover_declarations
                != other_configuration.recover_declarations
        {
            return;
        }
        if current_configuration
            .symbols
            .merge_from(&other_configuration.symbols)
            .is_err()
        {
            return;
        }

        self.module_map_compatible &= other.module_map_compatible
            && current_configuration.module_map == other_configuration.module_map;
        for (identity, incoming) in other.sources {
            match self.sources.entry(identity) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(incoming);
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().merge(incoming);
                }
            }
        }
    }

    pub(crate) fn reuses_module_map_facts(&self) -> bool {
        self.reuse_module_map_facts
    }

    fn matching_syntax(facts: &SourceFacts, source: &SourceFile) -> Option<Arc<Parse>> {
        (facts.syntax.tree.source() == source.text.as_ref()).then(|| Arc::clone(&facts.syntax))
    }
}
