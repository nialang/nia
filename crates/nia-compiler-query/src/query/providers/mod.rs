// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use nia_defs::DefKind;
use nia_executable_reachability::{
    ExecutableExtensionLookup, ExecutableRootDefs,
    compute_executable_reachability_incremental_with_timings,
    extend_incremental_executable_reachability_from_checked_module_with_timings,
    filter_semantic_facts_for_reachable_items,
};
use nia_program_signatures::{
    ProgramNonFunctionSignatureMaps, ProgramPublicSurfaceResolver, ProgramSignatureContext,
    ProgramSignatureResolvers, ProgramTraitMethodIndex,
};
use nia_symbol::SymbolId;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

fn compiler_target_data_layout(
    db: &QueryDb<CompilerContext>,
) -> QueryResult<nia_layout::TargetDataLayout> {
    let target = db.get(CompilerTargetQuery)?;
    Ok(nia_layout::TargetDataLayout::for_target(*target))
}

fn package_fields(
    db: &QueryDb<CompilerContext>,
    failure: &RefCell<Option<QueryError>>,
    module: ModuleId,
) -> Option<(String, String, String)> {
    let package = capture_query_failure(failure, db.get(ModulePackageIdentityQuery(module)))?;
    package.as_ref().as_ref().map(package_id_fields)
}

pub(in crate::query) fn package_id_fields(package: &PackageId) -> (String, String, String) {
    (
        package.namespace.clone(),
        package.name.clone(),
        package.version.as_str().to_owned(),
    )
}

mod body_check_flow;
mod body_executable;
mod body_signature_lookup;
pub(in crate::query) mod codegen;
pub(super) mod const_eval;
pub(in crate::query) mod executable_reachability;
mod extension_providers;
mod frontend;
mod layout_roots;
mod module_checks;
mod program_flow;
mod program_signatures;
mod semantic_inputs;
mod signature_const;
mod unused_imports;

use self::body_check_flow::*;
pub(in crate::query) use self::body_check_flow::{
    BodyCheckResolutionInputs, BodyCheckWithResolutionInputs, BodyLocalItemSignaturesQuery,
    full_body_check_resolution_inputs,
};
use self::body_executable::*;
pub(in crate::query) use self::body_executable::{
    ExecutableArrayLengthCacheKey, ExecutableFactLayoutCacheEntry,
    ExecutableGlobalInitializerCacheKey, ExecutableValueRefEdges, editor_body_at,
    editor_receiver_methods, provide_executable_function_body, provide_executable_static_init,
    provide_executable_value_ref_edges, provide_inferred_module_value_types,
};
use self::body_signature_lookup::*;
use self::codegen::*;
pub(in crate::query) use self::codegen::{
    provide_backend_finalization_task_context, provide_backend_item_plan,
    provide_backend_lowering_inputs, provide_backend_module_finalization,
    provide_backend_module_function_instance_plan, provide_backend_module_source_item_plan,
    provide_lowered_function_body, with_backend_finalization_schedule,
};
use self::const_eval::*;
pub(in crate::query) use self::executable_reachability::{
    ExecutableCheckRootsQuery, ExecutableFinalBodyQuery, ExecutableFinalLayoutQuery,
    ExecutableFinalSelectionQuery, ExecutablePrecheckedModuleQuery,
    ExecutableReachabilityPlanQuery, FinalConstModuleQuery, FinalConstValuesQuery,
    FinalTraitMethodIndexQuery, FinalVisibleTraitImplsQuery, const_declaration_demands,
    provide_executable_checked_module_facts, provide_executable_provider_demands,
};
use self::extension_providers::*;
pub(in crate::query) use self::frontend::*;
use self::layout_roots::*;
use self::module_checks::*;
pub(in crate::query) use self::program_flow::provide_codegen_preparation;
use self::program_flow::*;
use self::program_signatures::*;
use self::semantic_inputs::*;
use self::signature_const::{
    provide_signature_const_module, signature_const_array_lengths, signature_const_module_lowering,
    signature_const_values, signature_layouts_for_types, with_type_signature_const_input,
};
use self::unused_imports::unused_import_diagnostics;

pub(super) struct QueryPublicSurfaceLookup<'a> {
    db: &'a QueryDb<CompilerContext>,
    failure: RefCell<Option<QueryError>>,
    surfaces: RefCell<HashMap<ModuleId, Option<Arc<ModulePublicSurface>>>>,
    modules: RefCell<HashMap<(ModuleId, SymbolId), Option<ModuleId>>>,
    scopes: RefCell<HashMap<PublicSurfaceScopeQuery, nia_defs::ExportScope>>,
    values: RefCell<HashMap<(ModuleId, SymbolId), Option<nia_defs::PublicItem>>>,
    types: RefCell<HashMap<(ModuleId, SymbolId), Option<nia_defs::PublicItem>>>,
}

fn current_module_id(
    db: &QueryDb<CompilerContext>,
    failure: &RefCell<Option<QueryError>>,
    stable_key: &nia_imports::StableModuleKey,
) -> Option<ModuleId> {
    capture_query_failure(failure, db.get(CurrentModuleIdQuery(stable_key.clone())))
        .and_then(|module_id| *module_id)
}

impl<'a> QueryPublicSurfaceLookup<'a> {
    pub(super) fn new(db: &'a QueryDb<CompilerContext>) -> Self {
        Self {
            db,
            failure: RefCell::new(None),
            surfaces: RefCell::new(HashMap::new()),
            modules: RefCell::new(HashMap::new()),
            scopes: RefCell::new(HashMap::new()),
            values: RefCell::new(HashMap::new()),
            types: RefCell::new(HashMap::new()),
        }
    }

    pub(super) fn take_failure(&self) -> Option<QueryError> {
        self.failure.borrow_mut().take()
    }
}

impl PublicSurfaceLookup for QueryPublicSurfaceLookup<'_> {
    fn public_surface(&self, module_id: ModuleId) -> Option<Arc<ModulePublicSurface>> {
        if let Some(surface) = self.surfaces.borrow().get(&module_id) {
            return surface.clone();
        }
        let surface = capture_query_failure(
            &self.failure,
            self.db.get(ModulePublicSurfaceQuery(module_id)),
        )?
        .as_ref()
        .clone();
        self.surfaces
            .borrow_mut()
            .insert(module_id, surface.clone());
        surface
    }

    fn export_scope(
        &self,
        module: ModuleId,
        namespace: Option<nia_defs::PublicNamespace>,
        name: &SymbolId,
    ) -> nia_defs::ExportScope {
        let key = PublicSurfaceScopeQuery(module, namespace, *name);
        if let Some(scope) = self.scopes.borrow().get(&key) {
            return scope.clone();
        }
        let scope = capture_query_failure(&self.failure, self.db.get(key))
            .map(|scope| scope.as_ref().clone())
            .unwrap_or_default();
        self.scopes.borrow_mut().insert(key, scope.clone());
        scope
    }

    fn public_module(&self, module_id: ModuleId, name: &SymbolId) -> Option<ModuleId> {
        let key = (module_id, *name);
        if let Some(module) = self.modules.borrow().get(&key) {
            return *module;
        }
        let target = capture_query_failure(
            &self.failure,
            self.db.get(PublicSurfaceModuleQuery(module_id, *name)),
        )?;
        let module = match target.as_ref().as_ref() {
            Some(stable_key) => current_module_id(self.db, &self.failure, stable_key),
            None => None,
        };
        self.modules.borrow_mut().insert(key, module);
        module
    }

    fn public_value(&self, module_id: ModuleId, name: &SymbolId) -> Option<nia_defs::PublicItem> {
        let key = (module_id, *name);
        if let Some(item) = self.values.borrow().get(&key) {
            return item.clone();
        }
        let item = capture_query_failure(
            &self.failure,
            self.db.get(PublicSurfaceValueQuery(module_id, *name)),
        )?
        .as_ref()
        .clone();
        self.values.borrow_mut().insert(key, item.clone());
        item
    }

    fn public_type(&self, module_id: ModuleId, name: &SymbolId) -> Option<nia_defs::PublicItem> {
        let key = (module_id, *name);
        if let Some(item) = self.types.borrow().get(&key) {
            return item.clone();
        }
        let item = capture_query_failure(
            &self.failure,
            self.db.get(PublicSurfaceTypeQuery(module_id, *name)),
        )?
        .as_ref()
        .clone();
        self.types.borrow_mut().insert(key, item.clone());
        item
    }
}

impl ProgramPublicSurfaceResolver for QueryPublicSurfaceLookup<'_> {
    fn public_surface(&self, module_id: ModuleId) -> Option<Arc<ModulePublicSurface>> {
        PublicSurfaceLookup::public_surface(self, module_id)
    }
}

pub(super) struct QueryUsingScopeLookup<'a> {
    db: &'a QueryDb<CompilerContext>,
    module_id: ModuleId,
    failure: RefCell<Option<QueryError>>,
    modules: RefCell<HashMap<SymbolId, Option<ModuleId>>>,
    values: RefCell<HashMap<SymbolId, Option<nia_defs::UsingEntry>>>,
    types: RefCell<HashMap<SymbolId, Option<nia_defs::UsingEntry>>>,
    unresolved: RefCell<HashMap<SymbolId, bool>>,
}

impl<'a> QueryUsingScopeLookup<'a> {
    pub(super) fn new(db: &'a QueryDb<CompilerContext>, module_id: ModuleId) -> Self {
        Self {
            db,
            module_id,
            failure: RefCell::new(None),
            modules: RefCell::new(HashMap::new()),
            values: RefCell::new(HashMap::new()),
            types: RefCell::new(HashMap::new()),
            unresolved: RefCell::new(HashMap::new()),
        }
    }

    pub(super) fn take_failure(&self) -> Option<QueryError> {
        self.failure.borrow_mut().take()
    }
}

impl UsingScopeLookup for QueryUsingScopeLookup<'_> {
    fn using_module(&self, name: &SymbolId) -> Option<ModuleId> {
        if let Some(module) = self.modules.borrow().get(name) {
            return *module;
        }
        let target = capture_query_failure(
            &self.failure,
            self.db.get(UsingScopeModuleQuery(self.module_id, *name)),
        )?;
        let module = match target.as_ref().as_ref() {
            Some(stable_key) => current_module_id(self.db, &self.failure, stable_key),
            None => None,
        };
        self.modules.borrow_mut().insert(*name, module);
        module
    }

    fn using_value(&self, name: &SymbolId) -> Option<nia_defs::UsingEntry> {
        if let Some(entry) = self.values.borrow().get(name) {
            return entry.clone();
        }
        let entry = capture_query_failure(
            &self.failure,
            self.db.get(UsingScopeValueQuery(self.module_id, *name)),
        )?
        .as_ref()
        .clone();
        self.values.borrow_mut().insert(*name, entry.clone());
        entry
    }

    fn using_type(&self, name: &SymbolId) -> Option<nia_defs::UsingEntry> {
        if let Some(entry) = self.types.borrow().get(name) {
            return entry.clone();
        }
        let entry = capture_query_failure(
            &self.failure,
            self.db.get(UsingScopeTypeQuery(self.module_id, *name)),
        )?
        .as_ref()
        .clone();
        self.types.borrow_mut().insert(*name, entry.clone());
        entry
    }

    fn has_unresolved_using_name(&self, name: &SymbolId) -> bool {
        if let Some(unresolved) = self.unresolved.borrow().get(name) {
            return *unresolved;
        }
        let unresolved = capture_query_failure(
            &self.failure,
            self.db
                .get(UsingScopeUnresolvedQuery(self.module_id, *name)),
        )
        .is_some_and(|unresolved| *unresolved);
        self.unresolved.borrow_mut().insert(*name, unresolved);
        unresolved
    }

    fn unresolved_using(&self, name: &SymbolId) -> Option<nia_defs::UnresolvedUsing> {
        capture_query_failure(
            &self.failure,
            self.db.get(ModuleUsingScopeQuery(self.module_id)),
        )
        .and_then(|scope| scope.unresolved_using(name))
    }
}

type ChildModuleLookup = HashMap<(ModuleId, SymbolId), Option<(ModuleId, nia_ids::Visibility)>>;

pub(super) struct QueryModuleGraphLookup<'a> {
    db: &'a QueryDb<CompilerContext>,
    entry_module: ModuleId,
    failure: RefCell<Option<QueryError>>,
    package_roots: RefCell<HashMap<SymbolId, Option<ModuleId>>>,
    paths: RefCell<HashMap<ModuleId, Option<nia_imports::ModulePath>>>,
    parents: RefCell<HashMap<ModuleId, Option<ModuleId>>>,
    children: RefCell<ChildModuleLookup>,
    provider_dependencies: RefCell<HashMap<(ModuleId, bool), Vec<ModuleId>>>,
}

impl<'a> QueryModuleGraphLookup<'a> {
    pub(super) fn new(db: &'a QueryDb<CompilerContext>) -> QueryResult<Self> {
        let stable_key = db.get(ModuleGraphEntryQuery)?;
        let failure = RefCell::new(None);
        let entry_module = current_module_id(db, &failure, &stable_key).ok_or_else(|| {
            failure.borrow_mut().take().unwrap_or_else(|| {
                QueryError::internal("compiler entry stable key is absent from the module graph")
            })
        })?;
        Ok(Self {
            db,
            entry_module,
            failure: RefCell::new(None),
            package_roots: RefCell::new(HashMap::new()),
            paths: RefCell::new(HashMap::new()),
            parents: RefCell::new(HashMap::new()),
            children: RefCell::new(HashMap::new()),
            provider_dependencies: RefCell::new(HashMap::new()),
        })
    }

    pub(super) fn take_failure(&self) -> Option<QueryError> {
        self.failure.borrow_mut().take()
    }
}

impl ModuleGraphLookup for QueryModuleGraphLookup<'_> {
    fn root_module_for_segment(
        &self,
        current: ModuleId,
        segment: nia_imports::ModuleRootSegment,
    ) -> Option<ModuleId> {
        use nia_imports::ModuleRootSegment::*;
        match segment {
            Current => Some(current),
            Parent => self.parent_module(current),
            Root => self.current_package_root_module(current),
            Named(name) => {
                let root = capture_query_failure(
                    &self.failure,
                    self.db.get(ModuleNamedRootQuery(current, name)),
                )?;
                current_module_id(self.db, &self.failure, root.as_ref().as_ref()?)
            }
        }
    }

    fn entry_module(&self) -> ModuleId {
        self.entry_module
    }

    fn package_root_module(&self, package: &SymbolId) -> Option<ModuleId> {
        if let Some(module) = self.package_roots.borrow().get(package) {
            return *module;
        }
        let root =
            capture_query_failure(&self.failure, self.db.get(ModulePackageRootQuery(*package)))?;
        let module = match root.as_ref().as_ref() {
            Some(stable_key) => current_module_id(self.db, &self.failure, stable_key),
            None => None,
        };
        self.package_roots.borrow_mut().insert(*package, module);
        module
    }

    fn module_path(&self, module_id: ModuleId) -> Option<nia_imports::ModulePath> {
        if let Some(path) = self.paths.borrow().get(&module_id) {
            return path.clone();
        }
        let path =
            capture_query_failure(&self.failure, self.db.get(ModuleGraphPathQuery(module_id)))?
                .as_ref()
                .clone();
        self.paths.borrow_mut().insert(module_id, path.clone());
        path
    }

    fn source_path(&self, module_id: ModuleId) -> Option<nia_source::SourcePath> {
        capture_query_failure(&self.failure, self.db.get(ModuleGraphQuery))?
            .as_ref()
            .get(module_id)
            .map(|module| module.path.clone())
    }

    fn parent_module(&self, module_id: ModuleId) -> Option<ModuleId> {
        if let Some(parent) = self.parents.borrow().get(&module_id) {
            return *parent;
        }
        let parent = capture_query_failure(
            &self.failure,
            self.db.get(ModuleGraphParentQuery(module_id)),
        )?;
        let parent = match parent.as_ref().as_ref() {
            Some(stable_key) => current_module_id(self.db, &self.failure, stable_key),
            None => None,
        };
        self.parents.borrow_mut().insert(module_id, parent);
        parent
    }

    fn child_declaration(
        &self,
        module_id: ModuleId,
        name: &SymbolId,
    ) -> Option<(ModuleId, nia_ids::Visibility)> {
        let key = (module_id, *name);
        if let Some(child) = self.children.borrow().get(&key) {
            return *child;
        }
        let child = capture_query_failure(
            &self.failure,
            self.db.get(ModuleGraphChildQuery(module_id, *name)),
        )?;
        let child = match child.as_ref().as_ref() {
            Some((stable_key, visibility)) => current_module_id(self.db, &self.failure, stable_key)
                .map(|module_id| (module_id, *visibility)),
            None => None,
        };
        self.children.borrow_mut().insert(key, child);
        child
    }

    fn provider_dependencies(&self, module_id: ModuleId, trait_impls_only: bool) -> Vec<ModuleId> {
        let key = (module_id, trait_impls_only);
        if let Some(dependencies) = self.provider_dependencies.borrow().get(&key) {
            return dependencies.clone();
        }
        let stable_dependencies = capture_query_failure(
            &self.failure,
            self.db.get(ModuleGraphProviderDependenciesQuery(
                module_id,
                trait_impls_only,
            )),
        );
        let mut dependencies = Vec::new();
        if let Some(stable_dependencies) = stable_dependencies {
            dependencies.reserve(stable_dependencies.keys.len());
            for stable_key in &stable_dependencies.keys {
                let Some(module_id) = current_module_id(self.db, &self.failure, stable_key) else {
                    if self.failure.borrow().is_none() {
                        *self.failure.borrow_mut() = Some(QueryError::internal(format!(
                            "stable provider dependency `{}` is missing from the current module graph",
                            stable_key.source_identity().normalized_path()
                        )));
                    }
                    return Vec::new();
                };
                dependencies.push(module_id);
            }
        }
        self.provider_dependencies
            .borrow_mut()
            .insert(key, dependencies.clone());
        dependencies
    }
}

type ModulePublicSurfaceProvider =
    fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<Option<Arc<ModulePublicSurface>>>;

#[derive(Clone)]
pub(super) struct CompilerQueryProviders {
    pub(super) checked_program:
        fn(&QueryDb<CompilerContext>) -> QueryResult<CheckedProgramAnalysis>,
    pub(super) entry_checked_program:
        fn(&QueryDb<CompilerContext>, bool) -> QueryResult<CheckedProgramAnalysis>,
    pub(super) codegen_program: fn(&QueryDb<CompilerContext>) -> QueryResult<CodegenProgram>,
    pub(super) analyzable_module_ids:
        fn(&QueryDb<CompilerContext>) -> QueryResult<StableModuleSequence>,
    pub(super) semantic_module_ids:
        fn(&QueryDb<CompilerContext>) -> QueryResult<StableModuleSequence>,
    pub(super) module_item_tree:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleItemTree>,
    pub(super) active_module_item_tree:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ActiveModuleItemTree>,
    pub(super) full_module_item_tree:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleItemTree>,
    pub(super) full_active_module_item_tree:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ActiveModuleItemTree>,
    pub(super) module_defs:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleDefinitions>,
    pub(super) full_module_defs:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<FullModuleDefinitions>,
    pub(super) public_surfaces: fn(&QueryDb<CompilerContext>) -> QueryResult<PublicSurfacesValue>,
    pub(super) module_public_surface: ModulePublicSurfaceProvider,
    pub(super) public_using_scopes:
        fn(&QueryDb<CompilerContext>) -> QueryResult<PublicUsingScopesValue>,
    pub(super) module_using_scope:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleUsingScope>,
    pub(super) type_exposure_index:
        fn(&QueryDb<CompilerContext>) -> QueryResult<TypeExposureIndexValue>,
    pub(super) type_resolution:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleTypeResolution>,
    pub(super) declaration_type_resolution:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<TypeResolution>,
    pub(super) signature_type_resolution: fn(
        &QueryDb<CompilerContext>,
        ModuleId,
        nia_item_tree::SignatureItemSet,
    ) -> QueryResult<SignatureTypeResolution>,
    pub(super) signature_const_type_resolution:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<TypeResolution>,
    pub(super) type_lowering:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleTypeLowering>,
    pub(super) declaration_type_lowering:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<TypeLowering>,
    pub(super) signature_type_lowering: fn(
        &QueryDb<CompilerContext>,
        ModuleId,
        nia_item_tree::SignatureItemSet,
    ) -> QueryResult<SignatureTypeLowering>,
    pub(super) signature_const_type_lowering:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<TypeLowering>,
    pub(super) item_signatures:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleItemSignatures>,
    pub(super) signature_item_signatures: fn(
        &QueryDb<CompilerContext>,
        ModuleId,
        nia_item_tree::SignatureItemSet,
    ) -> QueryResult<SignatureItemSignatures>,
    pub(super) signature_const_item_signatures:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ItemSignatures>,
    pub(super) type_normalization:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleTypeNormalization>,
    pub(super) layout_type_normalization:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<TypeNormalization>,
    pub(super) signature_type_normalization: fn(
        &QueryDb<CompilerContext>,
        ModuleId,
        nia_item_tree::SignatureItemSet,
    ) -> QueryResult<SignatureTypeNormalization>,
    pub(super) signature_const_type_normalization:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<TypeNormalization>,
    pub(super) signature_const_module:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ConstModuleLowering>,
    pub(super) program_signature_module_ids: fn(
        &QueryDb<CompilerContext>,
        nia_item_tree::SignatureItemSet,
    ) -> QueryResult<StableModuleSequence>,
    pub(super) program_signature_module_eligibility: fn(
        &QueryDb<CompilerContext>,
        ModuleId,
        nia_item_tree::SignatureItemSet,
    ) -> QueryResult<bool>,
    pub(super) module_program_signature_facts: fn(
        &QueryDb<CompilerContext>,
        ModuleId,
        nia_item_tree::SignatureItemSet,
    )
        -> QueryResult<ModuleProgramSignatureFactsValue>,
    pub(super) module_abi_signature_facts:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleAbiSignatureFactsValue>,
    pub(super) extension_provider_summary: fn(
        &QueryDb<CompilerContext>,
        ModuleId,
    )
        -> QueryResult<nia_provider_summary::ProviderSummary>,
    pub(super) extension_provider_discovery_index:
        fn(&QueryDb<CompilerContext>) -> QueryResult<ExtensionProviderDiscoveryIndexValue>,
    pub(super) extension_provider_module_ids:
        fn(&QueryDb<CompilerContext>) -> QueryResult<StableModuleSequence>,
    pub(super) extension_provider_module_eligibility:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<bool>,
    pub(super) extension_signature_module_input:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ExtensionSignatureModuleInputValue>,
    pub(super) extension_trait_solving_module_facts:
        fn(
            &QueryDb<CompilerContext>,
            ModuleId,
        ) -> QueryResult<ExtensionTraitSolvingModuleFactsValue>,
    pub(super) extension_trait_impls_for_trait: fn(
        &QueryDb<CompilerContext>,
        nia_ty::TraitId,
    )
        -> QueryResult<ExtensionTraitImplsForTraitValue>,
    pub(super) program_trait_method_index:
        fn(&QueryDb<CompilerContext>) -> QueryResult<ProgramTraitMethodIndex>,
    pub(super) program_abi_signatures:
        fn(&QueryDb<CompilerContext>) -> QueryResult<ProgramAbiSignaturesValue>,
    pub(super) extension_provider_module_facts:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ExtensionProviderModuleFactsValue>,
    pub(super) extension_provider_validation_facts:
        fn(
            &QueryDb<CompilerContext>,
            ModuleId,
        ) -> QueryResult<ExtensionProviderValidationFactsValue>,
    pub(super) extension_method_index:
        fn(&QueryDb<CompilerContext>) -> QueryResult<ExtensionMethodIndexValue>,
    pub(super) extension_methods_named:
        fn(&QueryDb<CompilerContext>, SymbolId) -> QueryResult<ExtensionMethodsNamedValue>,
    pub(super) extension_method_by_id:
        fn(&QueryDb<CompilerContext>, GlobalDefId) -> QueryResult<ExtensionMethodByIdValue>,
    pub(super) extension_trait_signature_index:
        fn(&QueryDb<CompilerContext>) -> QueryResult<ExtensionTraitSignatureIndexValue>,
    pub(super) visible_extensions:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<VisibleExtensionsValue>,
    pub(super) visible_extension_scopes:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<VisibleExtensionScopesQueryValue>,
    pub(super) visible_trait_impls:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<VisibleTraitImplsValue>,
    pub(super) value_resolution:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleValueResolution>,
    pub(super) local_resolution:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleLocalResolution>,
    pub(super) semantic_use_table:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<nia_sema_ir::SemanticUseTable>,
    pub(super) constructor_check:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<nia_diagnostic::DiagnosticBundle>,
    pub(super) concrete_type_layout:
        fn(&QueryDb<CompilerContext>, ModuleId, InternedTyId) -> QueryResult<bool>,
    pub(super) const_module:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ConstModuleLowering>,
    pub(super) const_eval: fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleConstCheck>,
    pub(super) const_declaration_check:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ConstDeclarationCheck>,
    pub(super) const_array_lengths:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<nia_const_check::ConstArrayLengths>,
    pub(super) const_enum_values:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<nia_const_check::ConstEnumValues>,
    pub(super) const_values:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<nia_const_check::ConstValues>,
    pub(super) layouts: fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleLayouts>,
    pub(super) signature_layouts:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleLayouts>,
    pub(super) abi_check: fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleAbiCheck>,
    pub(super) static_check:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleStaticCheck>,
    pub(super) flow_check: fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleFlowCheck>,
    pub(super) body_check: fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<ModuleBodyCheck>,
    pub(super) checked_module:
        fn(&QueryDb<CompilerContext>, ModuleId) -> QueryResult<CheckedModule>,
    pub(super) checked_module_ids: fn(&QueryDb<CompilerContext>) -> QueryResult<Vec<ModuleId>>,
    pub(super) monomorphization:
        fn(&QueryDb<CompilerContext>) -> QueryResult<ProgramMonomorphization>,
    pub(super) backend_lowering:
        fn(&QueryDb<CompilerContext>) -> QueryResult<ProgramBackendLowering>,
}

impl Default for CompilerQueryProviders {
    fn default() -> Self {
        Self {
            checked_program: provide_checked_program,
            entry_checked_program: provide_entry_checked_program,
            codegen_program: provide_codegen_program,
            analyzable_module_ids: provide_analyzable_module_ids,
            semantic_module_ids: provide_semantic_module_ids,
            module_item_tree: provide_module_item_tree,
            active_module_item_tree: provide_active_module_item_tree,
            full_module_item_tree: provide_full_module_item_tree,
            full_active_module_item_tree: provide_full_active_module_item_tree,
            module_defs: provide_module_defs,
            full_module_defs: provide_full_module_defs,
            public_surfaces: provide_public_surfaces,
            module_public_surface: provide_module_public_surface,
            public_using_scopes: provide_public_using_scopes,
            module_using_scope: provide_module_using_scope,
            type_exposure_index: provide_type_exposure_index,
            type_resolution: provide_type_resolution,
            declaration_type_resolution: provide_declaration_type_resolution,
            signature_type_resolution: provide_signature_type_resolution,
            signature_const_type_resolution: provide_signature_const_type_resolution,
            type_lowering: provide_type_lowering,
            declaration_type_lowering: provide_declaration_type_lowering,
            signature_type_lowering: provide_signature_type_lowering,
            signature_const_type_lowering: provide_signature_const_type_lowering,
            item_signatures: provide_item_signatures,
            signature_item_signatures: provide_signature_item_signatures,
            signature_const_item_signatures: provide_signature_const_item_signatures,
            type_normalization: provide_type_normalization,
            layout_type_normalization: provide_layout_type_normalization,
            signature_type_normalization: provide_signature_type_normalization,
            signature_const_type_normalization: provide_signature_const_type_normalization,
            signature_const_module: provide_signature_const_module,
            program_signature_module_ids: provide_program_signature_module_ids,
            program_signature_module_eligibility: provide_program_signature_module_eligibility,
            module_program_signature_facts: provide_module_program_signature_facts,
            module_abi_signature_facts: provide_module_abi_signature_facts,
            extension_provider_summary: provide_extension_provider_summary,
            extension_provider_discovery_index: provide_extension_provider_discovery_index,
            extension_provider_module_ids: provide_extension_provider_module_ids,
            extension_provider_module_eligibility: provide_extension_provider_module_eligibility,
            extension_signature_module_input: provide_extension_signature_module_input,
            extension_trait_solving_module_facts: provide_extension_trait_solving_module_facts,
            extension_trait_impls_for_trait: provide_extension_trait_impls_for_trait,
            program_trait_method_index: provide_program_trait_method_index,
            program_abi_signatures: provide_program_abi_signatures,
            extension_provider_module_facts: provide_extension_provider_module_facts,
            extension_provider_validation_facts: provide_extension_provider_validation_facts,
            extension_method_index: provide_extension_method_index,
            extension_methods_named: provide_extension_methods_named,
            extension_method_by_id: provide_extension_method_by_id,
            extension_trait_signature_index: provide_extension_trait_signature_index,
            visible_extensions: provide_visible_extensions,
            visible_extension_scopes: provide_visible_extension_scopes,
            visible_trait_impls: provide_visible_trait_impls,
            value_resolution: provide_value_resolution,
            local_resolution: provide_local_resolution,
            semantic_use_table: provide_semantic_use_table,
            constructor_check: provide_constructor_check,
            concrete_type_layout: provide_concrete_type_layout,
            const_module: provide_const_module,
            const_eval: provide_const,
            const_declaration_check: body_executable::provide_const_declaration_check,
            const_array_lengths: provide_const_array_lengths,
            const_enum_values: provide_const_enum_values,
            const_values: provide_const_values,
            layouts: provide_layouts,
            signature_layouts: provide_signature_layouts,
            abi_check: provide_abi_check,
            static_check: provide_static_check,
            flow_check: provide_flow_check,
            body_check: provide_body_check,
            checked_module: provide_checked_module,
            checked_module_ids: provide_checked_module_ids,
            monomorphization: provide_monomorphization,
            backend_lowering: provide_backend_lowering,
        }
    }
}

fn empty_monomorphization() -> nia_monomorphize::Monomorphization {
    nia_monomorphize::Monomorphization {
        instances: Vec::new(),
        diagnostics: Vec::new(),
    }
}

fn empty_backend_lowering(
    optimization: OptimizationPolicy,
) -> QueryResult<nia_backend_lower::BackendLowering> {
    let program = nia_backend_ir::BackendProgram::new(Vec::new())?;
    Ok(nia_backend_lower::BackendLowering {
        codegen_partitions: program.codegen_partition_plan()?,
        program,
        owner_directory: Arc::new(nia_backend_ir::BackendModuleOwnerDirectory::default()),
        optimization,
        optimization_report: nia_backend_lower::BackendOptimizationReport::default(),
        diagnostics: Vec::new(),
    })
}

fn time_provider<T>(timings: TimingMode, name: &str, f: impl FnOnce() -> T) -> T {
    nia_timing::time_query(timings, name, f)
}

fn time_module_provider<T>(
    db: &QueryDb<CompilerContext>,
    name: &str,
    module_id: ModuleId,
    f: impl FnOnce() -> T,
) -> T {
    let timings = db.context().timings();
    if !timings.detail() {
        return f();
    }
    nia_timing::time_query(timings, &format!("{name}[{module_id:?}]"), f)
}
