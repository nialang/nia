// SPDX-License-Identifier: GPL-3.0-or-later
//! Executable examples for docs/dev/library-abi.md. The graph represents
//! already decoded, unique records. No native loader or stable ABI is implied.
use nia_abi_check::{AbiHiddenParam, AbiParam, AbiReturn, classify_nia_signature};
use nia_ids::ModuleIdAllocator;
use nia_layout::{TargetDataLayout, TypeLayout};
use nia_target::TargetConfig;
use nia_ty::{PrimitiveTy, TyKind, TypeStore};
use std::collections::{BTreeMap, BTreeSet};

type Key = &'static str;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Passing {
    Direct,
    Copy(u64),
    Omitted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ResultMode {
    Direct,
    Destination(u64),
    Omitted,
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Call {
    target: TargetDataLayout,
    parameters: Vec<(Key, Passing)>,
    result: (Key, ResultMode),
    hidden: Vec<AbiHiddenParam>,
}

fn classify(tracked: bool, marker: Key, perturb: bool) -> Call {
    let store = TypeStore::new().unwrap();
    let module = ModuleIdAllocator::new().unwrap().allocate().unwrap();
    let append = store.append_for_module(module);
    if perturb {
        append.primitive(PrimitiveTy::I32).unwrap();
    }
    let word = append.primitive(PrimitiveTy::I64).unwrap();
    let unit = append.intern(TyKind::Tuple(vec![])).unwrap();
    let pair = append.intern(TyKind::Tuple(vec![word, word])).unwrap();
    let signature = classify_nia_signature(
        &store,
        target(),
        [unit, word, pair],
        pair,
        tracked,
        |ty| {
            Some(if ty == unit {
                TypeLayout { size: 0, align: 1 }
            } else {
                TypeLayout {
                    size: if ty == pair { 16 } else { 8 },
                    align: 8,
                }
            })
        },
        |_, _| false,
    );
    let keys = [marker, "i64", "(i64,i64)"];
    assert_eq!(keys.len(), signature.parameters.len());
    let parameters = keys
        .into_iter()
        .zip(signature.parameters)
        .map(|(key, mode)| {
            (
                key,
                match mode {
                    AbiParam::Direct { .. } => Passing::Direct,
                    AbiParam::Indirect { align, .. } => Passing::Copy(align),
                    AbiParam::IgnoreZst => Passing::Omitted,
                },
            )
        })
        .collect();
    let result = match signature.return_mode {
        AbiReturn::Direct { .. } => ResultMode::Direct,
        AbiReturn::SRet { align, .. } => ResultMode::Destination(align),
        AbiReturn::IgnoreZst => ResultMode::Omitted,
        AbiReturn::Never => ResultMode::Never,
    };
    Call {
        target: signature.target,
        parameters,
        result: ("(i64,i64)", result),
        hidden: signature.hidden_parameters,
    }
}

fn target() -> TargetConfig {
    TargetConfig::parse("x86_64-unknown-linux").unwrap()
}

#[test]
fn physical_records_outlive_the_session_and_keep_omitted_source_slots() {
    let old = classify(true, "Unit", false);
    assert_eq!(old, classify(true, "Unit", true));
    assert_eq!(old.parameters[0].1, Passing::Omitted);
    assert_eq!(old.parameters[2].1, Passing::Copy(8));
    assert_eq!(old.result.1, ResultMode::Destination(8));
    assert_ne!(old, classify(true, "Marker", false));
    assert_ne!(old.hidden, classify(false, "Unit", false).hidden);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Edge {
    Requires(Key),
    Callback(Key),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Shape {
    Function(Call),
    Aggregate(TypeLayout, Vec<(Key, u64)>),
    Binding(Key),
}

#[derive(Clone)]
struct Record {
    shape: Shape,
    edges: Vec<Edge>,
    may_retain: BTreeSet<usize>,
}

#[derive(Clone)]
struct Library {
    series: Key,
    epoch: u32,
    target: TargetConfig,
    records: BTreeMap<Key, Record>,
}

#[derive(Debug, PartialEq, Eq)]
enum Difference {
    Domain,
    Missing(Key),
    Shape(Key),
    Effects(Key),
}

impl Library {
    fn accepts(&self, next: &Self, roots: &[Key]) -> Result<(), Difference> {
        if self.series != next.series || self.epoch != next.epoch || self.target != next.target {
            return Err(Difference::Domain);
        }
        let mut seen = BTreeSet::new();
        let mut work: Vec<_> = roots.iter().map(|&key| (key, false)).collect();
        while let Some((key, reverse)) = work.pop() {
            if !seen.insert((key, reverse)) {
                continue;
            }
            let old = self.records.get(key).ok_or(Difference::Missing(key))?;
            let new = next.records.get(key).ok_or(Difference::Missing(key))?;
            if old.shape != new.shape || old.edges != new.edges {
                return Err(Difference::Shape(key));
            }
            let (promise, implementation) = if reverse { (new, old) } else { (old, new) };
            if !implementation.may_retain.is_subset(&promise.may_retain) {
                return Err(Difference::Effects(key));
            }
            work.extend(old.edges.iter().map(|edge| match *edge {
                Edge::Requires(child) => (child, reverse),
                Edge::Callback(child) => (child, !reverse),
            }));
        }
        Ok(())
    }
}

fn library() -> Library {
    use Edge::*;
    let call = Record {
        shape: Shape::Function(classify(true, "Unit", false)),
        edges: vec![],
        may_retain: BTreeSet::from([2]),
    };
    Library {
        series: "example/frames/stable",
        epoch: 1,
        target: target(),
        records: BTreeMap::from([
            (
                "visit",
                Record {
                    edges: vec![Requires("Header"), Callback("callback")],
                    ..call.clone()
                },
            ),
            (
                "Header",
                Record {
                    shape: Shape::Aggregate(
                        TypeLayout { size: 16, align: 8 },
                        vec![("length", 0), ("next", 8)],
                    ),
                    edges: vec![Requires("Header")],
                    may_retain: BTreeSet::new(),
                },
            ),
            ("callback", call.clone()),
            (
                "read",
                Record {
                    edges: vec![Requires("Source.Item")],
                    ..call
                },
            ),
            (
                "Source.Item",
                Record {
                    shape: Shape::Binding("i128"),
                    edges: vec![],
                    may_retain: BTreeSet::new(),
                },
            ),
        ]),
    }
}

#[test]
fn binding_checks_used_roots_and_release_checks_all_promises() {
    let old = library();
    let mut next = old.clone();
    next.records.remove("read");
    assert_eq!(old.accepts(&next, &["visit"]), Ok(()));
    assert_eq!(
        old.accepts(&next, &["visit", "read"]),
        Err(Difference::Missing("read"))
    );
    next.records.remove("Header");
    assert_eq!(
        old.accepts(&next, &["visit"]),
        Err(Difference::Missing("Header"))
    );
}

#[test]
fn a_matching_data_model_cannot_substitute_for_the_target_or_series() {
    let old = library();
    for change in [
        (|l: &mut Library| l.target = TargetConfig::parse("x86_64-pc-windows-msvc").unwrap())
            as fn(&mut Library),
        |l| l.epoch += 1,
        |l| l.series = "another",
    ] {
        let mut next = old.clone();
        change(&mut next);
        assert_eq!(old.accepts(&next, &["visit"]), Err(Difference::Domain));
    }
}

#[test]
fn offsets_associated_types_and_hidden_parameters_are_observable() {
    let old = library();
    let mut next = old.clone();
    let Shape::Aggregate(_, fields) = &mut next.records.get_mut("Header").unwrap().shape else {
        unreachable!()
    };
    fields[0].1 = 8;
    fields[1].1 = 0;
    assert_eq!(
        old.accepts(&next, &["visit"]),
        Err(Difference::Shape("Header"))
    );
    next.records.get_mut("read").unwrap().shape = Shape::Function(classify(false, "Unit", true));
    assert_eq!(
        old.accepts(&next, &["read"]),
        Err(Difference::Shape("read"))
    );
    next.records.get_mut("Source.Item").unwrap().shape = Shape::Binding("u128");
    assert_eq!(
        next.accepts(&old, &["Source.Item"]),
        Err(Difference::Shape("Source.Item"))
    );
}

#[test]
fn effects_reverse_at_each_callback_even_on_recursive_paths() {
    let mut old = library();
    let mut next = old.clone();
    next.records.get_mut("visit").unwrap().may_retain.clear();
    assert_eq!(old.accepts(&next, &["visit"]), Ok(()));
    assert_eq!(
        next.accepts(&old, &["visit"]),
        Err(Difference::Effects("visit"))
    );
    next.records.get_mut("callback").unwrap().may_retain.clear();
    assert_eq!(
        old.accepts(&next, &["visit"]),
        Err(Difference::Effects("callback"))
    );

    for lib in [&mut old, &mut next] {
        lib.records.get_mut("visit").unwrap().edges = vec![Edge::Callback("visit")];
    }
    assert_eq!(
        old.accepts(&next, &["visit"]),
        Err(Difference::Effects("visit"))
    );
    for lib in [&mut old, &mut next] {
        lib.records.get_mut("visit").unwrap().edges = vec![Edge::Callback("callback")];
        lib.records.get_mut("callback").unwrap().edges = vec![Edge::Callback("visit")];
        lib.records.get_mut("callback").unwrap().may_retain.clear();
    }
    assert_eq!(old.accepts(&next, &["visit"]), Ok(()));
}
