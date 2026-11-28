// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProgramSignatureModuleIdsQuery(pub(super) nia_item_tree::SignatureItemSet);

impl QueryKey<CompilerContext> for ProgramSignatureModuleIdsQuery {
    type Value = StableModuleSequence;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "program_signature_module_ids"
    }

    fn description(&self) -> String {
        format!("program_signature_module_ids({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.program_signature_module_ids)(db, self.0)
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(stable_module_sequence_fingerprint(
            PROGRAM_SIGNATURE_MODULE_IDS_DOMAIN,
            value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProgramSignatureModuleEligibilityQuery(
    pub(super) ModuleId,
    pub(super) nia_item_tree::SignatureItemSet,
);

impl QueryKey<CompilerContext> for ProgramSignatureModuleEligibilityQuery {
    type Value = bool;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::StableValue;

    fn name() -> &'static str {
        "program_signature_module_eligibility"
    }

    fn description(&self) -> String {
        format!(
            "program_signature_module_eligibility({:?}, {:?})",
            self.0, self.1
        )
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.program_signature_module_eligibility)(db, self.0, self.1)
    }

    fn fingerprint(&self, value: &Self::Value) -> Option<QueryFingerprint> {
        Some(bool_query_fingerprint(
            PROGRAM_SIGNATURE_MODULE_ELIGIBILITY_DOMAIN,
            *value,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleProgramSignatureFactsQuery(
    pub(super) ModuleId,
    pub(super) nia_item_tree::SignatureItemSet,
);

impl QueryKey<CompilerContext> for ModuleProgramSignatureFactsQuery {
    type Value = ModuleProgramSignatureFactsValue;

    fn name() -> &'static str {
        "module_program_signature_facts"
    }

    fn description(&self) -> String {
        format!("module_program_signature_facts({:?}, {:?})", self.0, self.1)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.module_program_signature_facts)(db, self.0, self.1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ModuleAbiSignatureFactsQuery(pub(super) ModuleId);

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ModuleAbiSignatureFactsQueryValue {
    pub(super) structs: HashMap<GlobalDefId, StructSignature>,
    pub(super) unions: HashMap<GlobalDefId, UnionSignature>,
    pub(super) enums: HashMap<GlobalDefId, nia_item_signatures::EnumSignature>,
    pub(super) type_aliases: HashMap<GlobalDefId, nia_item_signatures::TypeAliasSignature>,
}

impl QueryKey<CompilerContext> for ModuleAbiSignatureFactsQuery {
    type Value = ModuleAbiSignatureFactsValue;

    fn name() -> &'static str {
        "module_abi_signature_facts"
    }

    fn description(&self) -> String {
        format!("module_abi_signature_facts({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.module_abi_signature_facts)(db, self.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ProgramExecutableNonFunctionSignatures {
    pub(super) globals: HashMap<GlobalDefId, ProgramGlobalSignature>,
    pub(super) consts: HashMap<GlobalDefId, ProgramConstSignature>,
    pub(super) structs: HashMap<GlobalDefId, ProgramStructSignature>,
    pub(super) unions: HashMap<GlobalDefId, ProgramUnionSignature>,
    pub(super) enums: HashMap<GlobalDefId, ProgramEnumSignature>,
    pub(super) type_aliases: HashMap<GlobalDefId, nia_item_signatures::ProgramTypeAliasSignature>,
    pub(super) traits: HashMap<GlobalDefId, ProgramTraitSignature>,
    pub(super) trait_impls: Vec<nia_item_signatures::ProgramTraitImplSignature>,
    pub(super) trait_impl_index: nia_item_signatures::ProgramTraitImplIndex,
    pub(super) trait_method_index: nia_program_signatures::ProgramTraitMethodIndex,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ProgramAbiSignaturesValue {
    pub(super) structs: HashMap<GlobalDefId, StructSignature>,
    pub(super) unions: HashMap<GlobalDefId, UnionSignature>,
    pub(super) enums: HashMap<GlobalDefId, nia_item_signatures::EnumSignature>,
    pub(super) type_aliases: HashMap<GlobalDefId, nia_item_signatures::TypeAliasSignature>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProgramTraitMethodIndexQuery;

impl QueryKey<CompilerContext> for ProgramTraitMethodIndexQuery {
    type Value = nia_program_signatures::ProgramTraitMethodIndex;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "program_trait_method_index"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.program_trait_method_index)(db)
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProgramTypeAliasSignatureQuery(pub(super) GlobalDefId);

impl QueryKey<CompilerContext> for ProgramTypeAliasSignatureQuery {
    type Value = Option<ProgramTypeAliasSignature>;

    fn name() -> &'static str {
        "program_type_alias_signature"
    }

    fn description(&self) -> String {
        format!("program_type_alias_signature({:?})", self.0)
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        Ok(db
            .get(ModuleProgramSignatureFactsQuery(
                self.0.module_id,
                nia_item_tree::SignatureItemSet::Types,
            ))?
            .type_aliases
            .get(&self.0)
            .cloned())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ProgramAbiSignaturesQuery;

impl QueryKey<CompilerContext> for ProgramAbiSignaturesQuery {
    type Value = ProgramAbiSignaturesValue;

    fn name() -> &'static str {
        "program_abi_signatures"
    }

    fn execute_result(&self, db: &QueryDb<CompilerContext>) -> QueryResult<Self::Value> {
        (db.context().providers.program_abi_signatures)(db)
    }
}
