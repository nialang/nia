// SPDX-License-Identifier: GPL-3.0-or-later
//! Finite provenance domain shared by local transfers and summary replay.
//!
//! An origin has one source, one current representation and one bounded
//! position in the output. Repeated casts, recursive calls and loop edges
//! cannot accumulate a history of operations in the fixed point.

use super::{CallableKey, StackStorage};
use nia_ids::{ClosureId, GlobalDefId};
use nia_span::Span;
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum InputRoot {
    Capture(usize),
    Parameter(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct InputSource {
    root: InputRoot,
    projections: AccessPath<AggregateProjection>,
}

impl InputSource {
    pub(super) fn capture(index: usize) -> Self {
        Self {
            root: InputRoot::Capture(index),
            projections: AccessPath::Known(Vec::new()),
        }
    }

    pub(super) fn parameter(index: usize) -> Self {
        Self {
            root: InputRoot::Parameter(index),
            projections: AccessPath::Known(Vec::new()),
        }
    }

    pub(super) fn project(&mut self, projection: AggregateProjection) {
        self.projections.push(projection);
    }
}

// Recursive aggregate types make access paths theoretically unbounded. Keep
// common paths precise and widen deeper paths to one conservative top value so
// interprocedural summary iteration always reaches a finite fixed point.
pub(super) const MAX_PROJECTION_DEPTH: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum AggregateProjection {
    Field(GlobalDefId),
    TupleField(usize),
    Element,
}

pub(super) type Provenances = BTreeSet<Provenance>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Origin {
    Input {
        source: InputSource,
        captured: bool,
    },
    Stack {
        depth: usize,
        storage: StackStorage,
        site: Span,
    },
    CapturedStack {
        depth: usize,
    },
    Callable {
        id: ClosureId,
        stack_backed: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Representation {
    Original,
    IntegerBits,
    RestoredPointer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Slot {
    Member(AggregateProjection),
    Capture(ClosureId, usize),
}

/// Input projections follow reads from the root. Output slots run from
/// the innermost value outwards. Both widen to an absorbing unknown path
/// that a later projection or overwrite cannot exclude.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum AccessPath<T> {
    Known(Vec<T>),
    Any,
}

impl<T: Copy> AccessPath<T> {
    fn push(&mut self, slot: T) {
        if let Self::Known(path) = self {
            if path.len() < MAX_PROJECTION_DEPTH {
                path.push(slot);
            } else {
                *self = Self::Any;
            }
        }
    }

    fn compose(&mut self, outer: &Self) {
        match outer {
            Self::Known(slots) => {
                for &slot in slots {
                    self.push(slot);
                }
            }
            Self::Any => *self = Self::Any,
        }
    }

    fn outer(&self) -> Option<T> {
        match self {
            Self::Known(path) => path.last().copied(),
            Self::Any => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Provenance {
    origin: Origin,
    representation: Representation,
    position: AccessPath<Slot>,
}

impl Provenance {
    fn new(origin: Origin) -> Self {
        Self {
            origin,
            representation: Representation::Original,
            position: AccessPath::Known(Vec::new()),
        }
    }

    pub(super) fn input(source: InputSource) -> Self {
        Self::new(Origin::Input {
            source,
            captured: false,
        })
    }

    pub(super) fn stack(depth: usize, storage: StackStorage, site: Span) -> Self {
        Self::new(Origin::Stack {
            depth,
            storage,
            site,
        })
    }

    pub(super) fn callable(id: ClosureId, stack_backed: bool) -> Self {
        Self::new(Origin::Callable { id, stack_backed })
    }

    pub(super) fn captured(mut self) -> Self {
        match &mut self.origin {
            Origin::Input { captured, .. } => *captured = true,
            Origin::Stack { depth, .. } => self.origin = Origin::CapturedStack { depth: *depth },
            Origin::Callable { .. } | Origin::CapturedStack { .. } => {}
        }
        self
    }

    pub(super) fn is_input(&self) -> bool {
        matches!(self.origin, Origin::Input { .. })
    }

    pub(super) fn uncaptured_input(&self) -> bool {
        matches!(
            self.origin,
            Origin::Input {
                captured: false,
                ..
            }
        )
    }

    pub(super) fn parameter(&self, captured_address: bool) -> Option<usize> {
        match &self.origin {
            Origin::Input { source, captured } if *captured == captured_address => {
                match source.root {
                    InputRoot::Parameter(index) => Some(index),
                    InputRoot::Capture(_) => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn has_address_bits(&self) -> bool {
        self.representation != Representation::Original
    }

    // Address bits remain in ABI transfer facts. They participate in
    // lexical escape diagnostics only while represented as addresses.
    fn live_address(&self) -> bool {
        self.representation != Representation::IntegerBits
    }

    pub(super) fn stack_address(&self) -> Option<(StackStorage, Span)> {
        match self.origin {
            Origin::Stack { storage, site, .. } if self.live_address() => Some((storage, site)),
            _ => None,
        }
    }

    pub(super) fn direct_stack_address(&self) -> bool {
        self.position.outer().is_none() && self.stack_address().is_some()
    }

    pub(super) fn stack_backed_callable(&self) -> bool {
        self.live_address()
            && matches!(
                self.origin,
                Origin::Callable {
                    stack_backed: true,
                    ..
                }
            )
    }

    pub(super) fn captured_stack_address(&self) -> bool {
        self.live_address() && matches!(self.origin, Origin::CapturedStack { .. })
    }

    pub(super) fn expires_at(&self, scopes: &HashMap<ClosureId, usize>, depth: usize) -> bool {
        self.live_address()
            && match self.origin {
                Origin::Callable {
                    id,
                    stack_backed: true,
                } => scopes.get(&id).is_some_and(|&scope| scope >= depth),
                Origin::CapturedStack { depth: scope } => scope >= depth,
                _ => false,
            }
    }

    pub(super) fn closure_id(&self) -> Option<ClosureId> {
        match self.origin {
            Origin::Callable { id, .. } if self.live_address() => Some(id),
            _ => None,
        }
    }

    pub(super) fn is_callable(&self, id: ClosureId) -> bool {
        matches!(&self.position, AccessPath::Known(path) if path.is_empty())
            && self.closure_id() == Some(id)
    }

    fn with_representation(mut self, representation: Representation) -> Self {
        if representation != Representation::Original {
            self.representation = representation;
        }
        self
    }

    fn with_slot(mut self, slot: Slot) -> Self {
        self.position.push(slot);
        self
    }
}

pub(super) fn address_as_integer(origins: Provenances) -> Provenances {
    origins
        .into_iter()
        .map(|p| p.with_representation(Representation::IntegerBits))
        .collect()
}

pub(super) fn pointer_from_integer(origins: Provenances) -> Provenances {
    origins
        .into_iter()
        .map(|p| p.with_representation(Representation::RestoredPointer))
        .collect()
}

pub(super) fn embed_projection(
    projection: AggregateProjection,
    origins: Provenances,
) -> Provenances {
    origins
        .into_iter()
        .map(|p| p.with_slot(Slot::Member(projection)))
        .collect()
}

pub(super) fn embed_projections(
    projections: &[AggregateProjection],
    origins: Provenances,
) -> Provenances {
    origins
        .into_iter()
        .map(|mut p| {
            for &projection in projections.iter().rev() {
                p.position.push(Slot::Member(projection));
            }
            p
        })
        .collect()
}

pub(super) fn project_origins(
    origins: Provenances,
    projection: AggregateProjection,
) -> Provenances {
    origins
        .into_iter()
        .filter_map(|mut p| {
            if let AccessPath::Known(path) = &mut p.position {
                match path.last() {
                    Some(Slot::Member(candidate)) if *candidate != projection => return None,
                    Some(Slot::Member(_)) => {
                        path.pop();
                    }
                    None if p.representation == Representation::Original => {
                        if let Origin::Input { source, .. } = &mut p.origin {
                            source.project(projection);
                        }
                    }
                    _ => {}
                }
            }
            Some(p)
        })
        .collect()
}

pub(super) fn remove_projection(origins: &mut Provenances, projections: &[AggregateProjection]) {
    origins.retain(|p| match &p.position {
        AccessPath::Any => !projections.is_empty(),
        AccessPath::Known(slots) => !slots
            .iter()
            .rev()
            .copied()
            .take(projections.len())
            .eq(projections.iter().copied().map(Slot::Member)),
    });
}

pub(super) fn closure_capture_origins(
    id: ClosureId,
    index: usize,
    origins: Provenances,
) -> Provenances {
    origins
        .into_iter()
        .map(|p| p.captured().with_slot(Slot::Capture(id, index)))
        .collect()
}

pub(super) fn input_provenances(origins: &Provenances) -> Provenances {
    origins
        .iter()
        .filter(|p| p.is_input())
        .cloned()
        .map(|mut p| {
            // Capture slots select inputs within a particular closure. The
            // enclosing summary publishes the captured address and its fields.
            if let AccessPath::Known(path) = &mut p.position {
                path.retain(|slot| matches!(slot, Slot::Member(_)));
            }
            p
        })
        .collect()
}

pub(super) fn input_origins(
    key: CallableKey,
    source: &InputSource,
    captures: &Provenances,
    args: &[Provenances],
) -> Provenances {
    let mut origins = match (source.root, key) {
        (InputRoot::Capture(index), CallableKey::Closure(id)) => captures
            .iter()
            .filter_map(|p| {
                // Select each origin independently. Discovering another
                // precise slot must never invalidate an opaque capture.
                let Some(Slot::Capture(owner, slot)) = p.position.outer() else {
                    return Some(p.clone());
                };
                if (owner, slot) != (id, index) {
                    return None;
                }
                let mut selected = p.clone();
                if let AccessPath::Known(path) = &mut selected.position {
                    path.pop();
                }
                Some(selected)
            })
            .collect(),
        (InputRoot::Capture(_), _) => captures.clone(),
        (InputRoot::Parameter(index), _) => args.get(index).cloned().unwrap_or_default(),
    };
    match &source.projections {
        AccessPath::Known(projections) => {
            for &projection in projections {
                origins = project_origins(origins, projection);
            }
            origins
        }
        AccessPath::Any => origins
            .into_iter()
            .map(|mut p| {
                p.position = AccessPath::Any;
                p
            })
            .collect(),
    }
}

pub(super) fn substitute_summary(
    template: &Provenances,
    key: CallableKey,
    captures: &Provenances,
    args: &[Provenances],
) -> Provenances {
    let mut result = Provenances::new();
    for output in template {
        let Origin::Input { source, captured } = &output.origin else {
            continue;
        };
        for input in input_origins(key, source, captures, args) {
            let mut value = if *captured { input.captured() } else { input };
            value.position.compose(&output.position);
            result.insert(value.with_representation(output.representation));
        }
    }
    result
}
