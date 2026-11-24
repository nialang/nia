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
    reuse_facts: bool,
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
    syntax: Weak<Parse>,
    pub(crate) parsed: Option<Weak<ParsedModuleValue>>,
    pub(crate) declarations: Option<Weak<ModuleDeclarationsValue>>,
    pub(crate) providers: Option<Weak<ProviderSummary>>,
    pub(crate) facade: Option<Weak<ModuleFacadeFacts>>,
}

impl SourceFrontendSnapshot {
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
            reuse_facts: false,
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
            let parsed = retirement.cached(&ParsedModuleQuery(file.version()))?;
            snapshot.sources.insert(
                file.path.identity(),
                SourceFacts {
                    syntax: Arc::downgrade(&parse),
                    parsed: parsed.as_ref().map(Arc::downgrade),
                    declarations: declarations.as_ref().map(Arc::downgrade),
                    providers: providers.as_ref().map(Arc::downgrade),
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
                && configuration.module_map == *module_map
                && configuration.recover_declarations == recover_declarations
        });
        self.reuse_facts = compatible.is_some();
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

    pub(crate) fn has_facts(&self) -> bool {
        self.reuse_facts && !self.sources.is_empty()
    }

    fn matching_syntax(facts: &SourceFacts, source: &SourceFile) -> Option<Arc<Parse>> {
        facts
            .syntax
            .upgrade()
            .filter(|parse| parse.tree.source() == source.text.as_ref())
    }
}
