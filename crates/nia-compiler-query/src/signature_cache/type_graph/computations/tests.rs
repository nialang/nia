// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use nia_ids::ModuleIdAllocator;
use nia_span::Span;

fn tree(
    owner: ModuleId,
    callee: ModuleId,
    ty: InternedTyId,
    name: nia_symbol::SymbolId,
) -> ConstComputation {
    let arg = |value| ConstGenericArg { ty, value };
    let term = |kind| {
        arg(ConstGenericValue::Computation(Arc::new(ConstComputation {
            module_id: owner,
            span: Span::new(9, 12),
            kind,
        })))
    };
    let n = arg(ConstGenericValue::GenericParam(name));
    let one = arg(ConstGenericValue::Int(IntConst::unsigned(1)));
    let associated = term(Kind::AssociatedConst(AssociatedConstProjection {
        self_ty: ty,
        trait_id: nia_ids::TraitId::Source(GlobalDefId {
            module_id: callee,
            def_id: DefId(42),
        }),
        name,
        trait_args: vec![ty],
        trait_const_args: vec![n.clone()],
    }));
    let call = term(Kind::Call {
        function: GlobalDefId {
            module_id: callee,
            def_id: DefId(41),
        },
        type_args: vec![(name, ty)],
        const_args: vec![(name, n.clone())],
        args: vec![term(Kind::Binary {
            op: ConstBinaryOp::Add,
            lhs: n.clone(),
            rhs: associated,
        })],
    });
    let failure = term(Kind::Fail("unselected".into()));
    ConstComputation {
        module_id: owner,
        span: Span::new(1, 30),
        kind: Kind::Match {
            scrutinee: n.clone(),
            arms: vec![
                ConstMatchArm {
                    patterns: vec![
                        ConstPattern::Value(one.clone()),
                        ConstPattern::Range {
                            start: one,
                            end: n,
                            inclusive: true,
                        },
                    ],
                    value: call,
                },
                ConstMatchArm {
                    patterns: vec![ConstPattern::Wildcard],
                    value: failure,
                },
            ],
        },
    }
}

#[test]
fn typed_operations_rebind_sources_and_keep_lazy_branches() {
    let ids = ModuleIdAllocator::new().unwrap();
    let owner = ids.allocate().unwrap();
    let callee = ids.allocate().unwrap();
    let store = TypeStore::new().unwrap();
    let ty = store
        .append_for_module(owner)
        .primitive(PrimitiveTy::Usize)
        .unwrap();
    let symbols = SymbolTable::new();
    let name = symbols.intern("N").unwrap();
    let paths = HashMap::from([(callee, "callee.nia".to_owned())]);
    let origin = TermSource {
        module: owner,
        len: 30,
        terms: Default::default(),
        sites: Default::default(),
        syntax: None,
    };
    let mut graph = TypeGraphEncoder {
        source: Some(&origin),
        terms: 0,
        type_store: &store,
        module_paths: &paths,
        symbols: &symbols,
        indexes: HashMap::new(),
        visiting: HashSet::new(),
        nodes: Vec::new(),
    };
    let mut bytes = Vec::new();
    let original = tree(owner, callee, ty, name);
    write_term(&mut bytes, &original, &mut graph, MAX_DEPTH).unwrap();
    assert_eq!(graph.terms, 5);
    assert!(write_term(&mut Vec::new(), &original, &mut graph, 1).is_err());
    let foreign = TermSource {
        module: callee,
        len: 30,
        terms: Default::default(),
        sites: Default::default(),
        syntax: None,
    };
    graph.source = Some(&foreign);
    assert!(write_term(&mut Vec::new(), &original, &mut graph, MAX_DEPTH).is_err());
    let new_owner = ids.allocate().unwrap();
    let new_callee = ids.allocate().unwrap();
    let new_store = TypeStore::new().unwrap();
    let new_symbols = SymbolTable::new();
    let modules = HashMap::from([("callee.nia".to_owned(), new_callee)]);
    let mut encoded = Vec::new();
    write_type_graph(&mut encoded, graph.nodes);
    let source = TermSource {
        module: new_owner,
        syntax: None,
        sites: Default::default(),
        len: 30,
        terms: Default::default(),
    };
    let types = read_type_graph(
        &mut Cursor::new(&encoded),
        encoded.len(),
        &modules,
        &new_symbols,
        &new_store,
        new_owner,
        Some(&source),
    )
    .unwrap()
    .unwrap();
    let reader = ConstReader {
        source: Some(&source),
        types: &types,
        modules: &modules,
        symbols: &new_symbols,
    };
    let decode = |bytes: &[u8], depth| reader.term(&mut Cursor::new(bytes), depth);
    let restored = decode(&bytes, MAX_DEPTH).unwrap();
    assert_eq!(source.terms.get(), 5);
    assert_eq!(restored.module_id, new_owner);
    assert_eq!(restored.span, original.span);
    let new_ty = new_store
        .append_for_module(new_owner)
        .primitive(PrimitiveTy::Usize)
        .unwrap();
    assert_eq!(
        *restored,
        tree(
            new_owner,
            new_callee,
            new_ty,
            new_symbols.intern("N").unwrap()
        )
    );
    let Kind::Match { arms, .. } = &restored.kind else {
        panic!("expected match")
    };
    let ConstGenericValue::Computation(fail) = &arms[1].value.value else {
        panic!("expected lazy failure")
    };
    assert_eq!(fail.module_id, new_owner);
    assert_eq!(fail.span, Span::new(9, 12));
    assert!(decode(&bytes, 1).is_none());
    assert!(decode(&bytes[..bytes.len() - 1], MAX_DEPTH).is_none());
    let missing = ConstReader {
        modules: &HashMap::new(),
        ..reader
    };
    assert!(missing.term(&mut Cursor::new(&bytes), MAX_DEPTH).is_none());
    let mut bad = bytes.clone();
    bad[16] = u8::MAX;
    assert!(decode(&bad, MAX_DEPTH).is_none());
    bad = bytes.clone();
    bad[8..16].copy_from_slice(&31u64.to_le_bytes());
    assert!(decode(&bad, MAX_DEPTH).is_none());
    source.terms.set(MAX_TERMS);
    assert!(decode(&bytes, MAX_DEPTH).is_none());
}
