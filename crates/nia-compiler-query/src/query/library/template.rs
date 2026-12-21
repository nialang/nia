// SPDX-License-Identifier: GPL-3.0-or-later
mod nominals;
mod traits;
use super::super::BodyCheckQuery;
use super::super::ModuleGraphQuery;
use super::{
    CompilerDatabase, ConstArrayLengthsQuery, ConstModuleQuery, ConstValuesQuery,
    ItemSignaturesQuery, TypeNormalizationQuery,
};
use nia_body_ir::{
    BuiltinConst, TypedBody, TypedCallee, TypedExpr, TypedExprKind, TypedLocalKind, TypedStmtKind,
};
use nia_ids::{BuiltinTraitMethod, GlobalDefId, InternedTyId};
use nia_item_signatures::{FunctionSignature, GenericParamSignatureKind};
use nia_package_metadata::library::{
    MAX_VALUE_PARTS,
    template::{
        Arithmetic, Binder, Binding, Bound, Comparison, Op, Pattern, Predicate, Template, Trait,
        TraitRef,
    },
};
use nia_query::QueryResult;
use nia_symbol::{SymbolId, stable_hash};
use nia_ty::{
    ConstBinaryOp, ConstComputationKind, ConstGenericValue, PrimitiveTy, TyKind,
    const_generic_value_from_array_len,
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Supply {
    pub(super) templates: Vec<Template>,
    pub(super) traits: Vec<Trait>,
    pub(super) nominals: Vec<nia_package_metadata::library::template::Nominal>,
}

#[derive(Clone)]
struct NativeFunctionCall {
    identity: String,
    name: String,
    parameters: Vec<InternedTyId>,
    result: InternedTyId,
}

pub(super) fn collect(
    db: &CompilerDatabase,
    module: nia_ids::ModuleId,
    roots: &[String],
) -> QueryResult<Result<Supply, String>> {
    match encode_supply(db, module, roots) {
        Ok(supply) => Ok(Ok(supply)),
        Err(EncodeError::Query(error)) => Err(error),
        Err(EncodeError::Unsupported(reason)) => Ok(Err(reason)),
    }
}

// Lookup failures, including cancellation, must escape the query. Only valid
// compiler results outside the wire language become publication diagnostics.
enum EncodeError {
    Query(nia_query::QueryError),
    Unsupported(String),
}
impl From<nia_query::QueryError> for EncodeError {
    fn from(error: nia_query::QueryError) -> Self {
        Self::Query(error)
    }
}
impl From<String> for EncodeError {
    fn from(reason: String) -> Self {
        Self::Unsupported(reason)
    }
}
impl From<&str> for EncodeError {
    fn from(reason: &str) -> Self {
        Self::Unsupported(reason.into())
    }
}
impl EncodeError {
    fn context(self, label: impl std::fmt::Display) -> Self {
        match self {
            Self::Unsupported(reason) => Self::Unsupported(format!("{label}: {reason}")),
            Self::Query(_) => self,
        }
    }
}

fn encode_supply(
    db: &CompilerDatabase,
    module: nia_ids::ModuleId,
    roots: &[String],
) -> Result<Supply, EncodeError> {
    let mut templates = Vec::new();
    if roots.is_empty() {
        return Ok(Supply::default());
    }
    let defs = db.source_definitions(module)?;
    let store = db.type_store();
    let mut native_functions = HashMap::new();
    let graph = db.db.get(ModuleGraphQuery)?;
    for module_node in graph.modules() {
        let Some(identity) = super::super::library_binding_identity(&module_node.path) else {
            continue;
        };
        let owner_defs = db.source_definitions(module_node.id)?;
        let signatures = db.db.get(ItemSignaturesQuery(module_node.id))?;
        for (&def_id, signature) in &signatures.semantic.functions {
            let Some(definition) = owner_defs.defs.get(def_id) else {
                continue;
            };
            if definition.kind != nia_defs::DefKind::Function
                || definition.parent.is_some()
                || definition.visibility != nia_ids::Visibility::Public
            {
                continue;
            }
            let Some(name) = db.source_symbol_text(definition.name) else {
                continue;
            };
            native_functions.insert(
                GlobalDefId {
                    module_id: module_node.id,
                    def_id,
                },
                NativeFunctionCall {
                    identity: identity.clone(),
                    name: name.to_string(),
                    parameters: signature
                        .params
                        .iter()
                        .map(|parameter| parameter.ty)
                        .collect(),
                    result: signature.return_type,
                },
            );
        }
    }
    let mut roots = roots.iter().collect::<Vec<_>>();
    roots.sort_unstable();
    let mut queue = Dependencies {
        db,
        native_functions,
        functions: Functions::default(),
        nominals: nominals::Nominals::default(),
    };
    let mut traits = traits::Traits::default();
    for name in roots {
        let symbol = SymbolId::from_stable_hash(stable_hash(name));
        let Some(id) = defs.module_scope.values.get(&symbol) else {
            return Err(format!("missing template `{name}`").into());
        };
        if !defs
            .defs
            .get(id)
            .is_some_and(|def| def.visibility == nia_ids::Visibility::Public)
        {
            return Err(format!("template `{name}` must be public").into());
        }
        queue.functions.export(
            nia_ids::GlobalDefId {
                module_id: module,
                def_id: id,
            },
            name,
        )?;
    }
    // Nominal bounds may discover new trait implementations and helpers.
    // Process both worklists to a fixed point, preserving first-use slots.
    let mut nominals = Vec::new();
    loop {
        let Some((key, name)) = queue.functions.next(templates.len()) else {
            let Some(decl) = queue.next_nominal(&mut traits, nominals.len())? else {
                break;
            };
            nominals.push(decl);
            continue;
        };
        // Resolve all semantic products in the defining module.
        let owner = key.module_id;
        let owner_defs = db.source_definitions(owner)?;
        let Some(definition) = owner_defs.defs.get(key.def_id) else {
            return Err("missing template function definition".into());
        };
        if definition.kind != nia_defs::DefKind::Function || definition.parent.is_some() {
            return Err("template calls require a top-level function".into());
        }
        let owner_signatures = db.db.get(ItemSignaturesQuery(owner))?;
        let Some(sig) = owner_signatures.semantic.functions.get(&key.def_id) else {
            return Err("missing template function signature".into());
        };
        let checked = db.db.get(BodyCheckQuery(owner))?;
        let Some(body) = checked.semantic.ir.function_bodies.get(&key) else {
            return Err("missing checked template function body".into());
        };
        let normalized = db.db.get(TypeNormalizationQuery(owner))?;
        let kind = |ty| store.get(normalized.semantic.normalize(ty));
        let lengths = db.db.get(ConstArrayLengthsQuery(owner))?;
        traits.register_bounds(&mut queue, kind, &sig.where_predicates)?;
        match extract(
            name.as_deref(),
            sig,
            body,
            kind,
            &lengths,
            &mut queue,
            &traits,
        ) {
            Ok(t) => templates.push(t),
            Err(reason) => {
                let source_name = db.source_symbol_text(definition.name);
                let label = name
                    .as_deref()
                    .or(source_name.as_deref())
                    .unwrap_or("private helper");
                return Err(reason.context(format!("unsupported template `{label}`")));
            }
        }
    }

    Ok(Supply {
        templates,
        traits: traits.declarations,
        nominals,
    })
}

struct Dependencies<'db> {
    db: &'db CompilerDatabase,
    native_functions: HashMap<GlobalDefId, NativeFunctionCall>,
    functions: Functions,
    nominals: nominals::Nominals,
}

// The sorted entry prefix fixes public indices. First use in checked IR
// assigns every other definition one private slot, shared across all roots.
#[derive(Default)]
struct Functions {
    slots: std::collections::HashMap<GlobalDefId, u32>,
    work: Vec<(GlobalDefId, Option<String>)>,
}

impl Functions {
    fn export(&mut self, id: GlobalDefId, name: &str) -> Result<(), String> {
        if self.slots.contains_key(&id) {
            return Err(format!("duplicate template `{name}`"));
        }
        let slot = self.reference(id)?;
        self.work[slot as usize].1 = Some(name.into());
        Ok(())
    }

    fn next(&self, index: usize) -> Option<(GlobalDefId, Option<String>)> {
        self.work.get(index).cloned()
    }

    fn reference(&mut self, id: GlobalDefId) -> Result<u32, &'static str> {
        if let Some(slot) = self.slots.get(&id) {
            return Ok(*slot);
        }
        if self.work.len() >= nia_package_metadata::library::template::MAX_DEFINITIONS {
            return Err("too many template dependencies");
        }
        let index = self.work.len() as u32;
        self.work.push((id, None));
        self.slots.insert(id, index);
        Ok(index)
    }
}

enum Input<'a> {
    Type(InternedTyId),
    Const(ConstGenericValue),
    Expr(&'a TypedExpr),
    Function(&'a TypedBody),
    Block(&'a TypedBody),
    Emit(Op),
    Enter(Vec<nia_ids::LocalId>),
    Prefix { op: Op, base: usize },
    ConstExpr(&'a nia_const_ir::ResolvedConstExpr),
}

fn extract<'a>(
    name: Option<&str>,
    sig: &FunctionSignature,
    body: &TypedBody,
    kind: impl Fn(InternedTyId) -> Option<&'a TyKind>,
    lengths: &nia_const_check::ConstArrayLengths,
    definitions: &mut Dependencies<'_>,
    traits: &traits::Traits,
) -> Result<Template, EncodeError> {
    if (name.is_some() && sig.generic_params.is_empty())
        || !sig.has_body
        || sig.is_const
        || sig.is_extern
        || sig.is_variadic
        || !sig.attributes.is_empty()
    {
        return Err("expected a generic runtime definition".into());
    }
    let mut encoder = Encoder {
        definitions,
        traits,
        generics: &sig.generic_params,
        params: Vec::new(),
        lengths,
        kind,
    };
    Ok(Template {
        name: name.map(str::to_owned),
        binders: encoder.binders()?,
        predicates: encoder.predicates(&sig.where_predicates)?,
        parameters: sig
            .params
            .iter()
            .map(|p| encoder.encode(Input::Type(p.ty)))
            .collect::<Result<_, _>>()?,
        result: encoder.encode(Input::Type(sig.return_type))?,
        body: encoder.body(sig, body)?,
    })
}

fn binder_kinds<'a>(
    kind: impl Fn(InternedTyId) -> Option<&'a TyKind>,
    params: &[nia_item_signatures::GenericParamSignature],
) -> Result<Vec<Binder>, &'static str> {
    params
        .iter()
        .map(|p| match p.kind {
            GenericParamSignatureKind::Type => Ok(Binder::Type),
            GenericParamSignatureKind::Const { ty }
                if matches!(kind(ty), Some(TyKind::Primitive(PrimitiveTy::Usize))) =>
            {
                Ok(Binder::Usize)
            }
            _ => Err("expected a type or usize binder"),
        })
        .collect::<Result<Vec<_>, _>>()
}

// The semantic IR groups types and constants separately. Each nominal or trait
// reference in the index uses the declaration order, including projections.
fn declaration_inputs<'a, 'b>(
    kind: impl Fn(InternedTyId) -> Option<&'a TyKind>,
    binders: &[Binder],
    types: &[InternedTyId],
    constants: &[nia_ty::ConstGenericArg],
) -> Result<Vec<Input<'b>>, &'static str> {
    let mut types = types.iter();
    let mut constants = constants.iter();
    let mut inputs = Vec::with_capacity(binders.len());
    for binder in binders {
        inputs.push(match binder {
            Binder::Type => Input::Type(*types.next().ok_or("missing type argument")?),
            Binder::Usize => {
                let arg = constants.next().ok_or("missing constant argument")?;
                if !matches!(kind(arg.ty), Some(TyKind::Primitive(PrimitiveTy::Usize))) {
                    return Err("expected usize argument");
                }
                Input::Const(arg.value.clone())
            }
        });
    }
    if types.next().is_some() || constants.next().is_some() {
        return Err("excess generic arguments");
    }
    Ok(inputs)
}

struct Encoder<'a, 'db, F> {
    definitions: &'a mut Dependencies<'db>,
    traits: &'a traits::Traits,
    generics: &'a [nia_item_signatures::GenericParamSignature],
    params: Vec<nia_ids::LocalId>,
    lengths: &'a nia_const_check::ConstArrayLengths,
    kind: F,
}

impl<'ty, F: Fn(InternedTyId) -> Option<&'ty TyKind>> Encoder<'_, '_, F> {
    fn external_call<'args>(
        &mut self,
        function: &NativeFunctionCall,
        args: &'args [TypedExpr],
        stack: &mut Vec<Input<'args>>,
    ) -> Result<Op, EncodeError> {
        if args.len() != function.parameters.len() {
            return Err("external library call arity mismatch".into());
        }
        stack.extend(args.iter().map(Input::Expr));
        let parameters = function
            .parameters
            .iter()
            .map(|&ty| self.encode(Input::Type(ty)))
            .collect::<Result<_, _>>()?;
        let result = self.encode(Input::Type(function.result))?;
        Ok(Op::LibraryCall {
            identity: function.identity.clone(),
            name: function.name.clone(),
            parameters,
            result,
        })
    }

    fn binders(&self) -> Result<Vec<Binder>, &'static str> {
        binder_kinds(&self.kind, self.generics)
    }

    fn body(&mut self, sig: &FunctionSignature, body: &TypedBody) -> Result<Vec<Op>, EncodeError> {
        self.params = body
            .locals
            .iter()
            .filter(|l| l.kind == TypedLocalKind::Param)
            .map(|local| local.id)
            .collect();
        if self.params.len() != sig.params.len() {
            return Err("missing parameter binding".into());
        }
        self.encode(Input::Function(body))
    }

    fn predicates(
        &mut self,
        clauses: &[nia_item_signatures::WherePredicateSignature],
    ) -> Result<Vec<Predicate>, EncodeError> {
        let mut predicates = Vec::new();
        for predicate in clauses {
            let mut bounds = Vec::new();
            for bound in &predicate.bounds {
                let (target, arguments, names) = match (self.kind)(bound.trait_ty) {
                    Some(TyKind::BuiltinTrait { trait_id, args }) => (
                        TraitRef::Builtin {
                            tag: trait_id.stable_tag(),
                        },
                        args.iter()
                            .map(|&ty| self.encode(Input::Type(ty)))
                            .collect::<Result<Vec<_>, _>>()?,
                        trait_id
                            .associated_types()
                            .iter()
                            .map(|a| a.name().to_owned())
                            .collect::<Vec<_>>(),
                    ),
                    Some(TyKind::Nominal {
                        def_id,
                        args,
                        const_args,
                    }) => {
                        let slot = self.traits.slot(*def_id)?;
                        (
                            TraitRef::Declared { slot },
                            self.trait_arguments(
                                &self.traits.declarations[slot as usize].binders,
                                args,
                                const_args,
                            )?,
                            self.traits.declarations[slot as usize].associated.clone(),
                        )
                    }
                    _ => return Err("unsupported trait bound".into()),
                };
                let mut bindings = Vec::new();
                for binding in &bound.associated_type_bindings {
                    let name = names
                        .iter()
                        .find(|name| SymbolId::from_stable_hash(stable_hash(name)) == binding.name)
                        .ok_or("unknown associated type")?;
                    bindings.push(Binding {
                        name: name.clone(),
                        ty: self.encode(Input::Type(binding.ty))?,
                    });
                }
                bounds.push(Bound {
                    target,
                    arguments,
                    bindings,
                });
            }
            predicates.push(Predicate {
                subject: self.encode(Input::Type(predicate.ty))?,
                bounds,
            });
        }

        Ok(predicates)
    }

    fn binder(&self, key: nia_symbol::SymbolId) -> Result<u32, &'static str> {
        self.generics
            .iter()
            .position(|p| p.name == key)
            .map(|i| i as u32)
            .ok_or("unknown binder")
    }

    fn trait_arguments(
        &mut self,
        binders: &[Binder],
        types: &[InternedTyId],
        constants: &[nia_ty::ConstGenericArg],
    ) -> Result<Vec<Vec<Op>>, EncodeError> {
        declaration_inputs(&self.kind, binders, types, constants)?
            .into_iter()
            .map(|input| self.encode(input))
            .collect()
    }

    fn call_arguments(
        &self,
        types: &[InternedTyId],
        const_args: &[nia_ty::ConstGenericArg],
        stack: &mut Vec<Input<'_>>,
    ) -> Result<(), &'static str> {
        stack.extend(types.iter().copied().map(Input::Type));
        for arg in const_args {
            if !self.is_usize(arg.ty) {
                return Err("expected usize template call argument");
            }
            stack.push(Input::Const(arg.value.clone()));
        }
        Ok(())
    }

    fn is_usize(&self, ty: InternedTyId) -> bool {
        matches!((self.kind)(ty), Some(TyKind::Primitive(PrimitiveTy::Usize)))
    }

    fn encode(&mut self, root: Input<'_>) -> Result<Vec<Op>, EncodeError> {
        let mut stack = vec![root];
        let mut ops = Vec::new();
        // Traverse right-to-left and reverse once to preserve operand order.
        while let Some(node) = stack.pop() {
            if ops.len() >= MAX_VALUE_PARTS {
                return Err("template expression too large".into());
            }

            ops.push(match node {
                Input::Function(body) | Input::Block(body) => {
                    self.block(body, matches!(node, Input::Function(_)), &mut stack)?;
                    continue;
                }
                Input::Expr(TypedExpr {
                    kind: TypedExprKind::Block(body),
                    ..
                }) => {
                    self.block(body, false, &mut stack)?;
                    continue;
                }
                Input::Emit(op) => op,
                Input::Enter(locals) => {
                    self.params.extend(locals);
                    continue;
                }
                Input::Prefix { op, base } => {
                    self.params.truncate(base);
                    op
                }
                Input::Type(ty) => self.ty(ty, &mut stack)?,
                Input::Const(value) => self.constant(value, &mut stack)?,
                Input::Expr(expr) => self.expression(expr, &mut stack)?,
                Input::ConstExpr(expr) => self.const_expression(expr, &mut stack)?,
            });
        }
        ops.reverse();
        Ok(ops)
    }

    fn ty(&mut self, ty: InternedTyId, stack: &mut Vec<Input<'_>>) -> Result<Op, EncodeError> {
        Ok(match (self.kind)(ty) {
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => {
                let (slot, header) = self
                    .definitions
                    .nominals
                    .reference(self.definitions.db, *def_id)?;
                stack.extend(declaration_inputs(
                    &self.kind,
                    &header.binders,
                    args,
                    const_args,
                )?);
                Op::NominalType { slot }
            }
            Some(TyKind::SelfParam) => Op::SelfType,
            Some(TyKind::GenericParam(name)) => Op::Param {
                index: self.binder(*name)?,
            },
            Some(TyKind::Projection {
                self_ty,
                trait_id: nia_ids::TraitId::Source(def_id),
                trait_args,
                trait_const_args,
                name,
            }) => {
                let slot = self.traits.slot(*def_id)?;
                let declaration = &self.traits.declarations[slot as usize];
                let associated = declaration
                    .associated
                    .iter()
                    .position(|member| SymbolId::from_stable_hash(stable_hash(member)) == *name)
                    .ok_or("unknown projected associated type")?;
                stack.push(Input::Type(*self_ty));
                stack.extend(declaration_inputs(
                    &self.kind,
                    &self.traits.declarations[slot as usize].binders,
                    trait_args,
                    trait_const_args,
                )?);
                Op::Projection {
                    slot,
                    associated: associated as u32,
                    arguments: declaration.binders.len() as u32,
                }
            }
            Some(TyKind::Primitive(p)) => Op::Primitive {
                ty: super::scalar(*p).ok_or("unsupported primitive")?,
            },
            Some(TyKind::Tuple(fields)) if fields.len() <= 64 => {
                stack.extend(fields.iter().copied().map(Input::Type));
                Op::TupleType {
                    fields: fields.len() as u32,
                }
            }
            Some(TyKind::Array { elem, len }) => {
                stack.push(Input::Type(*elem));
                stack.push(Input::Const(
                    const_generic_value_from_array_len(len).ok_or("unresolved array length")?,
                ));
                Op::Array
            }
            _ => return Err("unsupported template type".into()),
        })
    }

    fn constant(
        &self,
        value: ConstGenericValue,
        stack: &mut Vec<Input<'_>>,
    ) -> Result<Op, &'static str> {
        // Array lengths and nominal/trait arguments can all retain a
        // source site. Only its checked value or symbolic term is portable.
        let value = match value {
            ConstGenericValue::ConstExpr(id) => self
                .lengths
                .resolve(&id)
                .ok_or("unresolved template constant")?,
            value => value,
        };
        Ok(match value {
            ConstGenericValue::GenericParam(name) => Op::Constant {
                index: self.binder(name)?,
            },
            ConstGenericValue::Int(n) => Op::Literal {
                value: u64::try_from(n.bits()).map_err(|_| "invalid usize")?,
            },
            ConstGenericValue::Layout { builtin, ty } => {
                stack.push(Input::Type(ty));
                Op::Layout {
                    builtin: builtin.stable_tag(),
                }
            }
            ConstGenericValue::Computation(c) => {
                if let ConstComputationKind::AssociatedConst(projection) = &c.kind {
                    return self.associated_const_projection(projection, stack);
                }
                let ConstComputationKind::Binary { op, lhs, rhs } = &c.kind else {
                    return Err("unsupported const computation");
                };
                if !self.is_usize(lhs.ty) || !self.is_usize(rhs.ty) {
                    return Err("expected usize const operands");
                }
                stack.push(Input::Const(lhs.value.clone()));
                stack.push(Input::Const(rhs.value.clone()));
                Op::Binary {
                    op: match op {
                        ConstBinaryOp::Add => Arithmetic::Add,
                        ConstBinaryOp::Sub => Arithmetic::Sub,
                        ConstBinaryOp::Mul => Arithmetic::Mul,
                        ConstBinaryOp::Div => Arithmetic::Div,
                        ConstBinaryOp::Rem => Arithmetic::Rem,
                        _ => return Err("unsupported const operator"),
                    },
                }
            }
            _ => return Err("unsupported const expression"),
        })
    }

    fn associated_const_projection(
        &self,
        projection: &nia_ty::AssociatedConstProjection,
        stack: &mut Vec<Input<'_>>,
    ) -> Result<Op, &'static str> {
        let nia_ids::TraitId::Source(trait_id) = projection.trait_id else {
            return Err("builtin associated constants are not template projections");
        };
        let (slot, associated) = self.traits.associated_value(trait_id, projection.name)?;
        let declaration = &self.traits.declarations[slot as usize];
        stack.push(Input::Type(projection.self_ty));
        stack.extend(declaration_inputs(
            &self.kind,
            &declaration.binders,
            &projection.trait_args,
            &projection.trait_const_args,
        )?);
        Ok(Op::ConstProjection {
            slot,
            associated,
            arguments: declaration.binders.len() as u32,
        })
    }

    fn associated_const_value(
        &self,
        value: &nia_const_check::TypedConstValue,
    ) -> Result<Vec<Op>, &'static str> {
        let ty = value
            .ty
            .runtime()
            .ok_or("associated constant needs a concrete scalar type")?;
        let Some(TyKind::Primitive(primitive)) = (self.kind)(ty) else {
            return Err("associated constant templates currently require a primitive type");
        };
        let scalar = super::scalar(*primitive).ok_or("unsupported associated constant type")?;
        let op = match (&value.value, primitive) {
            (nia_const_check::ConstValue::Int(value), PrimitiveTy::Usize) => {
                if value.is_signed() && value.as_i128().is_some_and(|value| value < 0) {
                    return Err("negative usize associated constant");
                }
                Op::Literal {
                    value: u64::try_from(value.bits())
                        .map_err(|_| "usize associated constant exceeds u64")?,
                }
            }
            (nia_const_check::ConstValue::Int(value), PrimitiveTy::Char) => {
                let value = value
                    .as_i128()
                    .and_then(|value| u32::try_from(value).ok())
                    .and_then(char::from_u32)
                    .ok_or("invalid char associated constant")?;
                Op::Char {
                    value: value as u32,
                }
            }
            (nia_const_check::ConstValue::Int(value), primitive) if primitive.is_integer() => {
                let negative = value.is_signed() && value.as_i128().is_some_and(|value| value < 0);
                let magnitude = if negative {
                    value
                        .as_i128()
                        .ok_or("invalid signed associated constant")?
                        .unsigned_abs()
                } else {
                    value.bits()
                };
                Op::Integer {
                    ty: scalar,
                    negative,
                    high: (magnitude >> 64) as u64,
                    low: magnitude as u64,
                }
            }
            (nia_const_check::ConstValue::Bool(value), PrimitiveTy::Bool) => {
                Op::Bool { value: *value }
            }
            (nia_const_check::ConstValue::Float(value), PrimitiveTy::F32) => Op::Float {
                ty: scalar,
                bits: u64::from((*value as f32).to_bits()),
            },
            (nia_const_check::ConstValue::Float(value), PrimitiveTy::F64) => Op::Float {
                ty: scalar,
                bits: value.to_bits(),
            },
            _ => return Err("unsupported associated constant value"),
        };
        Ok(vec![op])
    }

    fn associated_const_initializer(
        &mut self,
        expression: &nia_const_ir::ResolvedConstExpr,
        ty: InternedTyId,
    ) -> Result<Vec<Op>, EncodeError> {
        if !self.is_usize(ty) {
            return Err(
                "generic associated constant templates currently require usize values".into(),
            );
        }
        self.encode(Input::ConstExpr(expression))
    }

    fn const_expression<'a>(
        &self,
        expression: &'a nia_const_ir::ResolvedConstExpr,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<Op, &'static str> {
        use nia_const_ir::ResolvedConstExprKind as Kind;

        Ok(match expression.kind() {
            Kind::ConstArgument(argument) if self.is_usize(argument.ty) => {
                return self.constant(argument.value.clone(), stack);
            }
            Kind::Integer(text) => Op::Literal {
                value: nia_literals::eval_int_literal(text)
                    .ok()
                    .and_then(|value| u64::try_from(value).ok())
                    .ok_or("associated constant usize literal exceeds u64")?,
            },
            Kind::LayoutBuiltin { builtin, type_arg } => {
                stack.push(Input::Type(type_arg.ty()));
                Op::Layout {
                    builtin: builtin.stable_tag(),
                }
            }
            Kind::Name(nia_const_ir::ConstNameResolution::GenericParam(name)) => Op::Constant {
                index: self.binder(*name)?,
            },
            Kind::Name(nia_const_ir::ConstNameResolution::AssociatedConstProjection(
                projection,
            )) => self.associated_const_projection(projection, stack)?,
            Kind::Binary { lhs, op, rhs } => {
                stack.push(Input::ConstExpr(lhs));
                stack.push(Input::ConstExpr(rhs));
                Op::Binary {
                    op: match op {
                        ConstBinaryOp::Add => Arithmetic::Add,
                        ConstBinaryOp::Sub => Arithmetic::Sub,
                        ConstBinaryOp::Mul => Arithmetic::Mul,
                        ConstBinaryOp::Div => Arithmetic::Div,
                        ConstBinaryOp::Rem => Arithmetic::Rem,
                        _ => return Err("unsupported generic associated constant operator"),
                    },
                }
            }
            _ => return Err("unsupported generic associated constant initializer"),
        })
    }

    // Schedule in source order. Reverse traversal starts with all locals
    // visible to the tail, then retracts each binding before its initializer.
    fn block<'a>(
        &self,
        body: &'a TypedBody,
        function: bool,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<(), EncodeError> {
        let (statements, tail) = match (body.stmts.as_slice(), body.tail.as_deref()) {
            (stmts, Some(tail)) => (stmts, tail),
            (
                [
                    stmts @ ..,
                    nia_body_ir::TypedStmt {
                        kind: TypedStmtKind::Return(Some(value)),
                        ..
                    },
                ],
                None,
            ) if function => (stmts, value),
            _ => return Err("expected a block result or final function return".into()),
        };
        if statements.is_empty() {
            stack.push(Input::Expr(tail));
            return Ok(());
        }
        if statements.len() > MAX_VALUE_PARTS / 3 {
            return Err("too many template bindings".into());
        }
        let mut locals = Vec::with_capacity(statements.len());
        stack.push(Input::Emit(Op::Block));
        for stmt in statements {
            let TypedStmtKind::Binding(binding) = &stmt.kind else {
                return Err("expected an immutable template binding before the result".into());
            };
            if binding.is_mutable {
                return Err("mutable template bindings are unsupported".into());
            }
            let value = binding
                .value
                .as_ref()
                .ok_or("expected a template initializer")?;
            stack.push(Input::Type(binding.ty));
            stack.push(Input::Expr(value));
            stack.push(Input::Prefix {
                op: Op::Let { mutable: false },
                base: self.params.len() + locals.len(),
            });
            locals.push(binding.local_id);
        }
        stack.push(Input::Expr(tail));
        stack.push(Input::Enter(locals));
        stack.push(Input::Emit(Op::EndBlock));
        Ok(())
    }

    fn expression<'a>(
        &mut self,
        expr: &'a TypedExpr,
        stack: &mut Vec<Input<'a>>,
    ) -> Result<Op, EncodeError> {
        Ok(match &expr.kind {
            TypedExprKind::Bool(value) => Op::Bool { value: *value },
            TypedExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let other = else_branch
                    .as_deref()
                    .ok_or("expected else in template if expression")?;
                stack.push(Input::Expr(cond));
                stack.push(Input::Block(then_branch));
                stack.push(Input::Expr(other));
                Op::IfElse
            }
            TypedExprKind::Local(id) => Op::Argument {
                index: self
                    .params
                    .iter()
                    .position(|p| p == id)
                    .ok_or("missing argument")? as u32,
            },
            TypedExprKind::ConstGeneric(arg) if self.is_usize(arg.ty) => {
                return self.constant(arg.value.clone(), stack).map_err(Into::into);
            }
            TypedExprKind::AssociatedConstProjection(projection) => {
                return self
                    .associated_const_projection(projection, stack)
                    .map_err(Into::into);
            }
            TypedExprKind::BuiltinValue(value) if self.is_usize(expr.ty) => {
                let value = match value {
                    BuiltinConst::Layout { builtin, ty } => ConstGenericValue::Layout {
                        builtin: *builtin,
                        ty: *ty,
                    },
                    BuiltinConst::Usize(n) => {
                        ConstGenericValue::Int(nia_ty::IntConst::unsigned((*n).into()))
                    }
                    BuiltinConst::Int(n) => ConstGenericValue::Int(*n),
                    _ => return Err("unsupported builtin".into()),
                };
                return self.constant(value, stack).map_err(Into::into);
            }
            TypedExprKind::Integer(text) if self.is_usize(expr.ty) => Op::Literal {
                value: nia_literals::eval_int_literal(text)
                    .ok()
                    .and_then(|n| u64::try_from(n).ok())
                    .ok_or("invalid usize literal")?,
            },
            TypedExprKind::Integer(text) => {
                let Some(TyKind::Primitive(p)) = (self.kind)(expr.ty) else {
                    return Err("expected a typed integer literal".into());
                };
                if !p.is_integer() {
                    return Err("unsupported literal type".into());
                }
                let value = nia_literals::eval_int_literal(text)
                    .ok()
                    .ok_or("integer literal too large")?;
                Op::Integer {
                    ty: super::scalar(*p).ok_or("unsupported integer type")?,
                    negative: false,
                    high: (value >> 64) as u64,
                    low: value as u64,
                }
            }
            TypedExprKind::Call {
                callee:
                    callee @ (TypedCallee::TraitMethod {
                        trait_id,
                        method_id,
                        self_ty,
                        trait_args,
                        trait_const_args,
                        args: types,
                        const_args,
                        ..
                    }
                    | TypedCallee::TraitAssociatedFunction {
                        trait_id,
                        method_id,
                        self_ty,
                        trait_args,
                        trait_const_args,
                        args: types,
                        const_args,
                        ..
                    }),
                args,
            } => {
                let (slot, method) = self.traits.method(*trait_id, *method_id)?;
                stack.push(Input::Type(*self_ty));
                stack.extend(declaration_inputs(
                    &self.kind,
                    &self.traits.declarations[slot as usize].binders,
                    trait_args,
                    trait_const_args,
                )?);
                self.call_arguments(types, const_args, stack)?;
                if let TypedCallee::TraitMethod { receiver, .. } = callee {
                    stack.push(Input::Expr(receiver));
                }
                stack.extend(args.iter().map(Input::Expr));
                Op::Dispatch {
                    slot,
                    method,
                    types: types.len() as u32,
                    constants: const_args.len() as u32,
                    values: args.len() as u32,
                }
            }
            TypedExprKind::Call {
                callee: TypedCallee::Function(id),
                args,
            } => {
                if let Some(function) = self.definitions.native_functions.get(id).cloned() {
                    return self.external_call(&function, args, stack);
                }
                stack.extend(args.iter().map(Input::Expr));
                Op::Call {
                    target: self.definitions.functions.reference(*id)?,
                    types: 0,
                    constants: 0,
                    values: args.len() as u32,
                }
            }
            TypedExprKind::Call {
                callee:
                    TypedCallee::FunctionInstance {
                        def_id,
                        args: types,
                        const_args,
                        ..
                    },
                args,
            } => {
                if let Some(function) = self.definitions.native_functions.get(def_id).cloned() {
                    if !types.is_empty() || !const_args.is_empty() {
                        return Err("external native exports must be closed functions".into());
                    }
                    return self.external_call(&function, args, stack);
                }
                self.call_arguments(types, const_args, stack)?;
                stack.extend(args.iter().map(Input::Expr));
                Op::Call {
                    target: self.definitions.functions.reference(*def_id)?,
                    types: types.len() as u32,
                    constants: const_args.len() as u32,
                    values: args.len() as u32,
                }
            }
            TypedExprKind::Binary { lhs, op, rhs } => {
                stack.push(Input::Expr(lhs));
                stack.push(Input::Expr(rhs));
                match op {
                    nia_ast::BinaryOp::And => Op::And,
                    nia_ast::BinaryOp::Or => Op::Or,
                    _ => return Err("unsupported template binary expression".into()),
                }
            }
            TypedExprKind::Call {
                callee: TypedCallee::BuiltinOperator(operator),
                args,
            } => {
                let method = operator.method().ok_or("invalid template operator")?;
                if method == BuiltinTraitMethod::Not {
                    let [value] = args.as_slice() else {
                        return Err("expected unary operator".into());
                    };
                    stack.push(Input::Expr(value));
                    Op::Not
                } else {
                    let [lhs, rhs] = args.as_slice() else {
                        return Err("expected binary operator".into());
                    };
                    stack.push(Input::Expr(lhs));
                    stack.push(Input::Expr(rhs));
                    binary_operator(method)?
                }
            }
            TypedExprKind::Tuple(fields) if fields.len() <= 64 => {
                stack.extend(fields.iter().map(Input::Expr));
                Op::Tuple {
                    fields: fields.len() as u32,
                }
            }
            TypedExprKind::Field { lhs, field } => {
                let Some(TyKind::Nominal { def_id, .. }) = (self.kind)(lhs.ty) else {
                    return Err("expected struct receiver".into());
                };
                let (slot, header) = self
                    .definitions
                    .nominals
                    .reference(self.definitions.db, *def_id)?;
                let index = header.member(*field)?;
                stack.push(Input::Expr(lhs));
                Op::StructField { slot, index }
            }
            TypedExprKind::Cast { expr: source, ty } => {
                let (Some(TyKind::Nominal { def_id, .. }), Some(TyKind::Primitive(p))) =
                    ((self.kind)(source.ty), (self.kind)(*ty))
                else {
                    return Err("expected an enum to integer cast".into());
                };
                if !p.is_integer() {
                    return Err("expected an integer cast target".into());
                }
                let (slot, _) = self
                    .definitions
                    .nominals
                    .reference(self.definitions.db, *def_id)?;
                stack.push(Input::Expr(source));
                Op::EnumCast {
                    slot,
                    ty: super::scalar(*p).ok_or("unsupported integer type")?,
                }
            }
            TypedExprKind::Match(value) => self.enum_match(value, stack)?,
            TypedExprKind::EnumVariant { variant, fields } => {
                let Some(TyKind::Nominal { def_id, .. }) = (self.kind)(expr.ty) else {
                    return Err("expected template enum".into());
                };
                let (slot, header) = self
                    .definitions
                    .nominals
                    .reference(self.definitions.db, *def_id)?;
                let variant = header.member(*variant)?;
                stack.push(Input::Type(expr.ty));
                stack.extend(fields.iter().map(Input::Expr));
                Op::EnumVariant { slot, variant }
            }
            TypedExprKind::StructLiteral { def_id, fields } => {
                let (slot, header) = self
                    .definitions
                    .nominals
                    .reference(self.definitions.db, *def_id)?;
                let order = fields
                    .iter()
                    .map(|field| {
                        let id = field.field.ok_or("missing struct initializer identity")?;
                        header.member(id)
                    })
                    .collect::<Result<_, _>>()?;
                stack.push(Input::Type(expr.ty));
                stack.extend(fields.iter().map(|f| Input::Expr(&f.value)));
                Op::StructLiteral {
                    slot,
                    fields: order,
                }
            }
            TypedExprKind::TupleField { lhs, index } => {
                stack.push(Input::Expr(lhs));
                Op::TupleField {
                    index: *index as u32,
                }
            }
            TypedExprKind::Index { lhs, index } => {
                stack.push(Input::Expr(lhs));
                stack.push(Input::Expr(index));
                Op::Index
            }
            _ => return Err("unsupported expression or external dependency".into()),
        })
    }
}

fn binary_operator(method: BuiltinTraitMethod) -> Result<Op, EncodeError> {
    use BuiltinTraitMethod as Method;
    let comparison = |op| Op::Compare { op };
    let arithmetic = |op| Op::Binary { op };
    Ok(match method {
        Method::Eq => comparison(Comparison::Eq),
        Method::Ne => comparison(Comparison::Ne),
        Method::Lt => comparison(Comparison::Lt),
        Method::Le => comparison(Comparison::Le),
        Method::Gt => comparison(Comparison::Gt),
        Method::Ge => comparison(Comparison::Ge),
        Method::Add => arithmetic(Arithmetic::Add),
        Method::Sub => arithmetic(Arithmetic::Sub),
        Method::Mul => arithmetic(Arithmetic::Mul),
        Method::Div => arithmetic(Arithmetic::Div),
        Method::Rem => arithmetic(Arithmetic::Rem),
        _ => return Err("unsupported template operator".into()),
    })
}
