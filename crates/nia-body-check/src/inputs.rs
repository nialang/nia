// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

/// A receiver method checked in the current lexical scope.
pub struct EditorMethodCandidate {
    /// Callable member name.
    pub name: SymbolId,
    /// Declaration when all accepted candidates have the same source.
    pub declaration: Option<GlobalDefId>,
}

/// The compiler context requested at a completion site.
#[derive(Clone, Copy)]
pub enum EditorMemberLookup<'a> {
    /// Check the receiver and the listed method candidates.
    Receiver {
        names: &'a [SymbolId],
        discover_providers: bool,
    },
    /// Resolve associated functions or the enum at an omitted member site.
    Omitted { names: &'a [SymbolId] },
}

/// One editor-only member lookup in the lexical context of its expression.
pub struct EditorMethodProbe<'a> {
    pub(crate) receiver: Span,
    pub(crate) lookup: EditorMemberLookup<'a>,
    pub(crate) result: RefCell<Option<EditorReceiver>>,
}

/// Type and applicable methods for the receiver expression at a probe site.
pub struct EditorReceiver {
    /// Receiver type after resolving aliases.
    pub ty: InternedTyId,
    /// Methods applicable in the receiver's lexical context.
    pub methods: Vec<EditorMethodCandidate>,
}

impl<'a> EditorMethodProbe<'a> {
    pub fn new(receiver: Span, lookup: EditorMemberLookup<'a>) -> Self {
        Self {
            receiver,
            lookup,
            result: RefCell::new(None),
        }
    }

    pub fn into_receiver(self) -> Option<EditorReceiver> {
        self.result.into_inner()
    }
}

#[derive(Debug, Clone, Copy)]
/// Const products made available while checking function bodies.
pub struct BodyConst<'a> {
    /// Evaluated const values keyed by global/local identity.
    pub values: &'a HashMap<ConstKey, ConstValue>,
    /// Local scalar constants whose values are supplied per generic instance.
    pub symbolic_locals: &'a HashMap<LocalId, nia_ty::ConstGenericArg>,
    /// Initializers whose evaluation failed and was reported at the root.
    pub failed: &'a HashSet<ConstKey>,
    /// Const values paired with inferred runtime types.
    pub typed_values: &'a HashMap<ConstKey, TypedConstValue>,
    /// Array lengths computed by the const prerequisite phase.
    pub array_lengths: &'a HashMap<nia_ids::GlobalConstExprId, u64>,
    /// Const expressions written in types whose evaluation failed.
    pub failed_const_exprs: &'a HashSet<nia_ids::GlobalConstExprId>,
    /// Terms of the generic const expressions written in types.
    pub symbolic_const_exprs: &'a HashMap<nia_ids::GlobalConstExprId, nia_ty::ConstGenericArg>,
}

impl<'a> BodyConst<'a> {
    /// What const analysis found for the array length `id`, for layout.
    pub fn array_length(
        &self,
        id: &nia_ids::GlobalConstExprId,
    ) -> Option<nia_layout::ArrayLengthValue> {
        nia_const_check::array_length_value(self.array_lengths, self.failed_const_exprs, id)
    }

    /// Builds a body-check view from cached const phases.
    pub fn from_phases(values: &'a ConstValues, array_lengths: &'a ConstArrayLengths) -> Self {
        Self {
            values: &values.values,
            symbolic_locals: &values.symbolic_locals,
            failed: &values.failed,
            typed_values: &values.typed_values,
            array_lengths: &array_lengths.values,
            failed_const_exprs: &array_lengths.failed,
            symbolic_const_exprs: &array_lengths.symbolic,
        }
    }
}

#[derive(Clone, Copy)]
/// Lazy cross-module const maps used by body checking.
pub struct ProgramConstMaps<'a> {
    /// Loads const values for another module.
    pub values: &'a dyn Fn(ModuleId) -> Option<Arc<ConstValues>>,
    /// Loads array lengths for another module.
    pub array_lengths: &'a dyn Fn(ModuleId) -> Option<Arc<ConstArrayLengths>>,
    /// Loads resolved const IR for another module.
    pub module: &'a dyn Fn(ModuleId) -> Option<Arc<ResolvedConstModule>>,
}

impl fmt::Debug for ProgramConstMaps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgramConstMaps")
            .field("values", &true)
            .field("array_lengths", &true)
            .field("module", &true)
            .finish()
    }
}

impl ProgramConstMaps<'_> {
    /// Creates a context whose cross-module providers all return unavailable.
    pub fn empty() -> Self {
        Self {
            values: &no_program_const_values,
            array_lengths: &no_program_const_array_lengths,
            module: &no_program_const_module,
        }
    }
}

fn no_program_const_values(_: ModuleId) -> Option<Arc<ConstValues>> {
    None
}

fn no_program_const_array_lengths(_: ModuleId) -> Option<Arc<ConstArrayLengths>> {
    None
}

fn no_program_const_module(_: ModuleId) -> Option<Arc<ResolvedConstModule>> {
    None
}

#[derive(Debug, Clone, Copy, Default)]
/// Selects body-check work by declaration kind and executable reachability.
pub enum BodyCheckFilter<'a> {
    /// Checks all active items.
    #[default]
    All,
    /// Checks only const declarations.
    ConstDeclarations,
    /// Infers types from module-scope global and const initializers without
    /// checking function bodies. Associated constants keep their owner context.
    ModuleValueTypes,
    /// Checks reachable functions only.
    ReachableFunctions(&'a HashSet<GlobalDefId>),
    /// Checks selected functions/globals with prior-product reuse markers.
    ReachableItems {
        /// Reachable function identities.
        functions: &'a HashSet<GlobalDefId>,
        /// Reachable global identities.
        globals: &'a HashSet<GlobalDefId>,
        /// Functions already covered by a prior product.
        already_checked_functions: Option<&'a HashSet<GlobalDefId>>,
        /// Globals already covered by a prior product.
        already_checked_globals: Option<&'a HashSet<GlobalDefId>>,
    },
}

type ExtensionMethodsNamed<'a> = &'a dyn Fn(&SymbolId) -> Vec<ExtensionMethod>;
type ModuleExtensionMethodsNamed<'a> = &'a dyn Fn(ModuleId, &SymbolId) -> Vec<ExtensionMethod>;

#[derive(Clone, Copy)]
/// Optional program-wide providers used during body checking.
pub struct BodyProgramContext<'a> {
    /// Loads definitions for another module.
    pub defs: Option<&'a dyn Fn(ModuleId) -> Option<Arc<DefCollection>>>,
    /// Loads another module's source path.
    pub module_source_path: Option<&'a dyn Fn(ModuleId) -> Option<SourcePath>>,
    /// Loads the stable package/module identity for another module.
    pub module_path: Option<&'a dyn Fn(ModuleId) -> Option<nia_imports::ModulePath>>,
    /// Loads another module's exact source text.
    pub module_source_text: Option<&'a dyn Fn(ModuleId) -> Option<Arc<str>>>,
    /// Loads normalized types for another module.
    pub type_normalizations: Option<&'a dyn Fn(ModuleId) -> Option<Arc<TypeNormalization>>>,
    /// Loads extension-module normalized types.
    pub extension_type_normalizations:
        Option<&'a dyn Fn(ModuleId) -> Option<Arc<TypeNormalization>>>,
    /// Loads item signatures for another module.
    pub signatures: Option<&'a dyn Fn(ModuleId) -> Option<Arc<ItemSignatures>>>,
    /// Loads trait declarations for cross-module associated projections.
    pub trait_signatures: Option<&'a dyn Fn(ModuleId) -> Option<Arc<ItemSignatures>>>,
    /// Loads layouts for another module.
    pub layouts: Option<&'a dyn Fn(ModuleId) -> Option<Arc<Layouts>>>,
    /// Lays out a concrete type that no layout product holds. Products root
    /// the types their module names; checking creates more, such as `W[u8]`
    /// from `where W[T]: Sized` at a call with `T = u8`, or an array whose
    /// length is still a const expression. Layout is the one definition of
    /// `Sized` for these: the products above cache it for their roots, and
    /// this computes it for the rest.
    pub type_layout: Option<&'a dyn Fn(InternedTyId) -> bool>,
    /// Loads visible extension methods.
    pub visible_extensions: Option<&'a dyn Fn(ModuleId) -> Option<Arc<VisibleExtensionMethods>>>,
    /// Resolves one extension method by stable identity.
    pub extension_method_by_id: Option<&'a dyn Fn(GlobalDefId) -> Option<ExtensionMethod>>,
    /// Resolves extension methods by source name.
    pub extension_methods_named: Option<ExtensionMethodsNamed<'a>>,
    /// Resolves a module's own extension declarations by name.
    pub module_extension_methods_named: Option<ModuleExtensionMethodsNamed<'a>>,
    /// Checks member access after its defining scope has been established.
    pub member_visibility_allows: Option<&'a dyn Fn(Visibility, ModuleId) -> bool>,
    /// Resolves the package identity (namespace, name, version) for a module.
    pub package_for_module: Option<nia_const_check::PackageForModule<'a>>,
}

impl BodyProgramContext<'_> {
    /// Creates a context with every optional provider unavailable.
    pub fn empty() -> Self {
        Self {
            defs: None,
            module_source_path: None,
            module_path: None,
            module_source_text: None,
            type_normalizations: None,
            extension_type_normalizations: None,
            signatures: None,
            trait_signatures: None,
            layouts: None,
            type_layout: None,
            visible_extensions: None,
            extension_method_by_id: None,
            extension_methods_named: None,
            module_extension_methods_named: None,
            member_visibility_allows: None,
            package_for_module: None,
        }
    }
}

impl fmt::Debug for BodyProgramContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BodyProgramContext")
            .field("defs", &self.defs.is_some())
            .field("module_source_path", &self.module_source_path.is_some())
            .field("module_path", &self.module_path.is_some())
            .field("package_for_module", &self.package_for_module.is_some())
            .field("module_source_text", &self.module_source_text.is_some())
            .field("type_normalizations", &self.type_normalizations.is_some())
            .field(
                "extension_type_normalizations",
                &self.extension_type_normalizations.is_some(),
            )
            .field("signatures", &self.signatures.is_some())
            .field("trait_signatures", &self.trait_signatures.is_some())
            .field("layouts", &self.layouts.is_some())
            .field("type_layout", &self.type_layout.is_some())
            .field(
                "extension_method_by_id",
                &self.extension_method_by_id.is_some(),
            )
            .field(
                "extension_methods_named",
                &self.extension_methods_named.is_some(),
            )
            .field(
                "module_extension_methods_named",
                &self.module_extension_methods_named.is_some(),
            )
            .field(
                "member_visibility_allows",
                &self.member_visibility_allows.is_some(),
            )
            .finish()
    }
}

#[derive(Clone, Copy)]
/// Visible extension methods and an optional lazy refresh provider.
pub struct BodyVisibleExtensions<'a> {
    /// Current visible extension set.
    pub methods: &'a VisibleExtensionMethods,
    /// Optional provider used when visibility is queried lazily.
    pub lazy: Option<&'a dyn Fn() -> Arc<VisibleExtensionMethods>>,
}

#[derive(Clone)]
/// Complete local and program context for one body-check query.
pub struct BodyCheckInput<'a> {
    /// Shared interned type store.
    pub type_store: &'a nia_ty::TypeStore,
    /// Source revision used for identity validation.
    pub source_version: Option<SourceVersion>,
    /// Source path for diagnostics.
    pub source_path: &'a SourcePath,
    /// Exact source text used to resolve stable line and scalar-column coordinates.
    pub source_text: &'a str,
    /// Symbol table for names and diagnostics.
    pub symbols: &'a SymbolTable,
    /// Node-origin table for versioned AST keys.
    pub origins: &'a NodeOriginTable,
    /// Active item tree selecting the current revision.
    pub active_item_tree: &'a ActiveModuleItemTree,
    /// Definition identities for the local module.
    pub defs: &'a DefCollection,
    /// Resolved value identities.
    pub values: &'a ValueResolution,
    /// Resolved local identities.
    pub locals: &'a LocalResolution,
    /// Semantic use facts.
    pub semantic_uses: &'a SemanticUseTable,
    /// Type-name resolutions and deferred ambiguous type candidates.
    pub type_resolution: &'a nia_type_resolve::TypeResolution,
    /// Lowered runtime type information.
    pub lowered: &'a TypeLowering,
    /// Local-module signatures.
    pub signatures: BodyLocalSignatures<'a>,
    /// Const signatures used by initializer checks.
    pub const_signatures: &'a ItemSignatures,
    /// Type normalization service.
    pub normalization: &'a TypeNormalization,
    /// Optional facts from an earlier query.
    pub seed: Option<BodyCheckSeed<'a>>,
    /// Target layout and primitive configuration.
    pub target: &'a TargetConfig,
    /// Instruction sets guaranteed for every function in this build.
    pub cpu_features: nia_target::CpuFeatures,
    /// Cached const evaluation products.
    pub const_eval: BodyConst<'a>,
    /// Resolved const module for local initializers.
    pub const_module: &'a ResolvedConstModule,
    /// Computed layouts.
    pub layouts: &'a dyn nia_layout::LocalLayouts,
    /// Visible extension methods.
    pub extensions: &'a VisibleExtensionMethods,
    /// Optional lazy extension refresh.
    pub lazy_extensions: Option<&'a dyn Fn() -> Arc<VisibleExtensionMethods>>,
    /// Program-local extension methods.
    pub program_extension_methods: &'a ExtensionMethods,
    /// Optional cross-module providers.
    pub program: BodyProgramContext<'a>,
    /// Program-wide signature scope.
    pub program_signatures: ProgramSignatureContext<'a>,
    /// Function signature visibility scope.
    pub function_scope: FunctionCheckScope,
    /// Lazy cross-module const products.
    pub program_const: ProgramConstMaps<'a>,
    /// Product/reachability filter.
    pub filter: BodyCheckFilter<'a>,
    /// Requested output product.
    pub product: BodyCheckProduct,
    /// Optional prior checked product for reuse.
    pub prechecked: Option<PrecheckedBodyCheck>,
}

#[derive(Clone, Copy)]
/// Seed semantic facts reused by an incremental body-check query.
pub struct BodyCheckSeed<'a> {
    /// Previously inferred global types.
    pub global_types: &'a HashMap<GlobalDefId, InternedTyId>,
    /// Previously inferred constant types.
    pub const_types: &'a HashMap<GlobalDefId, InternedTyId>,
    /// Source-level issues from global type inference.
    pub global_type_issues:
        Option<&'a HashMap<GlobalDefId, nia_item_signatures::ProgramGlobalTypeIssue>>,
}

#[derive(Debug, Clone, Copy)]
/// Local signatures projected from one item-signature product.
pub struct BodyLocalSignatures<'a> {
    /// Function signatures.
    pub functions: &'a HashMap<DefId, FunctionSignature>,
    /// Global signatures.
    pub globals: &'a HashMap<DefId, GlobalSignature>,
    /// Const signatures.
    pub consts: &'a HashMap<DefId, ConstSignature>,
    /// Struct signatures.
    pub structs: &'a HashMap<DefId, StructSignature>,
    /// Union signatures.
    pub unions: &'a HashMap<DefId, UnionSignature>,
    /// Enum signatures.
    pub enums: &'a HashMap<DefId, EnumSignature>,
    /// Type-alias signatures.
    pub type_aliases: &'a HashMap<DefId, TypeAliasSignature>,
    /// Trait signatures.
    pub traits: &'a HashMap<DefId, TraitSignature>,
    /// Trait implementation signatures.
    pub trait_impls: &'a [TraitImplSignature],
}

impl<'a> BodyLocalSignatures<'a> {
    /// Projects all local signature maps from an item-signature product.
    pub fn from_item_signatures(signatures: &'a ItemSignatures) -> Self {
        Self {
            functions: &signatures.functions,
            globals: &signatures.globals,
            consts: &signatures.consts,
            structs: &signatures.structs,
            unions: &signatures.unions,
            enums: &signatures.enums,
            type_aliases: &signatures.type_aliases,
            traits: &signatures.traits,
            trait_impls: &signatures.trait_impls,
        }
    }
}

#[derive(Clone, Copy)]
/// Body-check inputs using one program-wide signature scope.
pub struct BodyCheckWithProgramSignaturesInput<'a> {
    /// Shared interned type store.
    pub type_store: &'a nia_ty::TypeStore,
    /// Source revision.
    pub source_version: Option<SourceVersion>,
    /// Source path for diagnostics.
    pub source_path: &'a SourcePath,
    /// Exact source text.
    pub source_text: &'a str,
    /// Symbol table.
    pub symbols: &'a SymbolTable,
    /// Node-origin table.
    pub origins: &'a NodeOriginTable,
    /// Active item tree.
    pub active_item_tree: &'a ActiveModuleItemTree,
    /// Definition identities.
    pub defs: &'a DefCollection,
    /// Value identities.
    pub values: &'a ValueResolution,
    /// Local identities.
    pub locals: &'a LocalResolution,
    /// Semantic use facts.
    pub semantic_uses: &'a SemanticUseTable,
    /// Type-name resolutions and deferred ambiguous type candidates.
    pub type_resolution: &'a nia_type_resolve::TypeResolution,
    /// Lowered types.
    pub lowered: &'a TypeLowering,
    /// Program-wide signatures.
    pub signatures: &'a ItemSignatures,
    /// Type normalization.
    pub normalization: &'a TypeNormalization,
    /// Target configuration.
    pub target: &'a TargetConfig,
    /// Instruction sets guaranteed for every function in this build.
    pub cpu_features: nia_target::CpuFeatures,
    /// Cached const products.
    pub const_eval: BodyConst<'a>,
    /// Resolved const module.
    pub const_module: &'a ResolvedConstModule,
    /// Visible extension methods.
    pub extensions: &'a VisibleExtensionMethods,
    /// Program extension methods.
    pub program_extension_methods: &'a ExtensionMethods,
    /// Optional cross-module providers.
    pub program: BodyProgramContext<'a>,
    /// Program signature context.
    pub program_signatures: ProgramSignatureContext<'a>,
    /// Function lookup scope.
    pub function_scope: FunctionCheckScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Determines whether function lookup is local or program-wide.
pub enum FunctionCheckScope {
    /// Resolve functions from the active module only.
    LocalModule,
    /// Resolve functions through program signatures.
    ProgramSignatures,
}
