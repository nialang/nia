// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

impl BodyCheck {
    /// Whether the diagnostics for a single body forbid const execution.
    pub fn rejects_execution(diagnostics: &[Diagnostic]) -> bool {
        diagnostics
            .iter()
            .any(|d| d.severity() == nia_diagnostic::Severity::Error)
    }
}

#[derive(Debug, Clone, PartialEq)]
/// Outputs produced by one body-check query.
pub struct BodyCheck {
    /// Internal compiler failure encountered while producing this product.
    pub internal_error: Option<nia_ice::Ice>,
    /// Typed Body IR, when the selected product emits it.
    pub ir: Arc<BodyIr>,
    /// Semantic facts collected from checked expressions and calls.
    pub facts: Arc<SemanticFacts>,
    /// Global type inference issues produced while checking initializers.
    pub global_type_issues: HashMap<GlobalDefId, nia_item_signatures::ProgramGlobalTypeIssue>,
    /// Constant initializers whose checking reported an error. Body checking
    /// owns their typing; evaluating them only observes that error again.
    pub body_check_rejections: nia_const_check::BodyCheckRejections,
    /// Complete executable references from static initializers by global identity.
    pub static_init_refs: HashMap<GlobalDefId, nia_function_ir::FunctionBodyRefs>,
    /// Function identities checked by this product.
    pub checked_functions: HashSet<GlobalDefId>,
    /// Cross-module provider facts demanded during checking.
    pub provider_demands: Arc<HashSet<ProviderDemand>>,
    /// Provider demands grouped by owning function.
    pub provider_demands_by_function: HashMap<GlobalDefId, HashSet<ProviderDemand>>,
    /// Demands observed outside a function, including during initializer checking.
    pub unowned_provider_demands: HashSet<ProviderDemand>,
    /// Diagnostic ownership aligned with the diagnostics vector.
    pub diagnostic_owners: Vec<Option<GlobalDefId>>,
    /// Diagnostics emitted by body checking.
    pub diagnostics: Arc<Vec<Diagnostic>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Selects which body-check product is materialized.
pub enum BodyCheckProduct {
    /// Emit facts, Body IR, and static initializer products.
    Full,
    /// Check lowering diagnostics without regenerating previously verified bodies.
    Diagnostics,
    /// Emit semantic facts only.
    FactsOnly,
    /// Emit Body IR without static initializer products.
    BodyOnly,
    /// Emit static initializer products only.
    StaticInitOnly,
}

#[derive(Debug, Clone, PartialEq)]
/// Prior body-check outputs available for incremental reuse.
pub struct PrecheckedBodyCheck {
    /// Previously produced Body IR.
    pub ir: BodyIr,
    /// Previously collected semantic facts.
    pub facts: SemanticFacts,
    /// Source-level issues from global type inference.
    pub global_type_issues: HashMap<GlobalDefId, nia_item_signatures::ProgramGlobalTypeIssue>,
    /// Constant initializers previously rejected.
    pub body_check_rejections: nia_const_check::BodyCheckRejections,
    /// Previously checked function identities.
    pub checked_functions: HashSet<GlobalDefId>,
    /// Unchanged functions whose lowering emitted no diagnostics or extra facts.
    pub verified_lowerings: Arc<HashSet<GlobalDefId>>,
    /// Diagnostic ownership for retained diagnostics.
    pub diagnostic_owners: Vec<Option<GlobalDefId>>,
    /// Previously emitted diagnostics.
    pub diagnostics: Vec<Diagnostic>,
}
