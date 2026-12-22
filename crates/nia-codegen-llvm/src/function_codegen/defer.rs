// SPDX-License-Identifier: GPL-3.0-or-later
//! Each registration captures the prefix active immediately before it.
//! A cleanup that changes the destination starts from that prefix, never
//! from the original exit or the scope's final list of registrations.
use super::FunctionCodegen;
use nia_diagnostic::Diagnostic;
use nia_function_ir::{FunctionBlockId, FunctionDeferBody, FunctionScope, FunctionScopeId};
use nia_llvm::basic_block::BasicBlock;
use nia_span::Span;
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    graph: usize,
    id: FunctionScopeId,
}

struct Graph<'ctx> {
    // Deferred CFGs have local scope IDs and can branch to enclosing CFGs.
    owner: Option<usize>,
    parents: HashMap<FunctionScopeId, Option<FunctionScopeId>>,
    heads: HashMap<FunctionScopeId, usize>,
    blocks: HashMap<FunctionBlockId, (FunctionScopeId, BasicBlock<'ctx>)>,
}

struct Registration<'ir> {
    scope: Scope,
    previous: Option<usize>,
    body: &'ir FunctionDeferBody,
}

pub(super) struct Pending<'ctx> {
    pub(super) registration: usize,
    pub(super) entry: BasicBlock<'ctx>,
    pub(super) next: BasicBlock<'ctx>,
    pub(super) on_return: bool,
}

#[derive(Default)]
pub(super) struct Cleanups<'ir, 'ctx> {
    graphs: Vec<Graph<'ctx>>,
    registrations: Vec<Registration<'ir>>,
    active: Option<usize>,
    entries: HashMap<(usize, BasicBlock<'ctx>), BasicBlock<'ctx>>,
    pub(super) pending: VecDeque<Pending<'ctx>>,
    pub(super) return_block: Option<(BasicBlock<'ctx>, Span)>,
}

impl<'ir, 'ctx> Cleanups<'ir, 'ctx> {
    pub(super) fn enter_graph(
        &mut self,
        owner: Option<usize>,
        scopes: &[FunctionScope],
        blocks: HashMap<FunctionBlockId, (FunctionScopeId, BasicBlock<'ctx>)>,
    ) {
        self.graphs.push(Graph {
            owner,
            parents: scopes.iter().map(|s| (s.id, s.parent)).collect(),
            heads: HashMap::new(),
            blocks,
        });
    }

    pub(super) fn body(&self, registration: usize) -> &'ir FunctionDeferBody {
        self.registrations[registration].body
    }

    pub(super) fn enter_block(
        &mut self,
        block: FunctionBlockId,
        scope: FunctionScopeId,
    ) -> BasicBlock<'ctx> {
        let graph = self.graphs.last().unwrap();
        let mut current = Some(scope);
        while let Some(id) = current {
            if let Some(head) = graph.heads.get(&id) {
                self.active = Some(*head);
                return graph.blocks[&block].1;
            }
            current = graph.parents[&id];
        }
        self.active = graph
            .owner
            .and_then(|owner| self.registrations[owner].previous);
        graph.blocks[&block].1
    }

    pub(super) fn register(&mut self, id: FunctionScopeId, body: &'ir FunctionDeferBody) {
        let index = self.registrations.len();
        let scope = Scope {
            graph: self.graphs.len() - 1,
            id,
        };
        self.registrations.push(Registration {
            scope,
            previous: self.active,
            body,
        });
        self.graphs[scope.graph].heads.insert(id, index);
        self.active = Some(index);
    }

    fn resolve(&self, id: FunctionBlockId) -> Option<(Scope, BasicBlock<'ctx>)> {
        let mut graph = self.graphs.len() - 1;
        loop {
            let current = &self.graphs[graph];
            if let Some(&(id, block)) = current.blocks.get(&id) {
                return Some((Scope { graph, id }, block));
            }
            graph = self.registrations[current.owner?].scope.graph;
        }
    }

    // Keep the registrations in the target scope and all its ancestors.
    // Completing a defer normally keeps the entire captured prefix: its
    // continuation already encodes which parts of that prefix must run.
    fn contains(&self, mut target: Scope, ancestor: Scope) -> bool {
        while target.graph != ancestor.graph {
            let Some(owner) = self.graphs[target.graph].owner else {
                return false;
            };
            target = self.registrations[owner].scope;
        }
        let graph = &self.graphs[target.graph];
        let mut current = Some(target.id);
        while let Some(id) = current {
            if id == ancestor.id {
                return true;
            }
            current = graph.parents[&id];
        }
        false
    }

    pub(super) fn active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn edge(
        &mut self,
        codegen: &FunctionCodegen<'_, 'ctx, '_>,
        span: Span,
        target: FunctionBlockId,
    ) -> Result<BasicBlock<'ctx>, Diagnostic> {
        let (scope, destination) = self
            .resolve(target)
            .ok_or_else(|| codegen.error(span, "missing function branch target"))?;
        self.chain(codegen, destination, Some(scope))
    }

    pub(super) fn resume(
        &mut self,
        codegen: &FunctionCodegen<'_, 'ctx, '_>,
        owner: usize,
        next: BasicBlock<'ctx>,
    ) -> Result<BasicBlock<'ctx>, Diagnostic> {
        self.chain(codegen, next, Some(self.registrations[owner].scope))
    }

    pub(super) fn returning(
        &mut self,
        codegen: &FunctionCodegen<'_, 'ctx, '_>,
        span: Span,
    ) -> Result<BasicBlock<'ctx>, Diagnostic> {
        let next = if let Some((entry, _)) = self.return_block {
            entry
        } else {
            let entry = codegen
                .module
                .context
                .append_basic_block(codegen.llvm_function, "return.cleanup")?;
            self.return_block = Some((entry, span));
            entry
        };
        self.chain(codegen, next, None)
    }

    pub(super) fn diverging(
        &mut self,
        codegen: &FunctionCodegen<'_, 'ctx, '_>,
        target: BasicBlock<'ctx>,
    ) -> Result<BasicBlock<'ctx>, Diagnostic> {
        self.chain(codegen, target, None)
    }

    fn chain(
        &mut self,
        codegen: &FunctionCodegen<'_, 'ctx, '_>,
        mut next: BasicBlock<'ctx>,
        target: Option<Scope>,
    ) -> Result<BasicBlock<'ctx>, Diagnostic> {
        let on_return = self.return_block.is_some_and(|(block, _)| block == next);
        let mut cursor = self.active;
        let mut exited = Vec::new();
        while let Some(id) = cursor {
            let registration = &self.registrations[id];
            if target.is_some_and(|target| self.contains(target, registration.scope)) {
                break;
            }
            exited.push(id);
            cursor = registration.previous;
        }
        // Build suffixes from the outside in, emit in execution order.
        // Sharing by both registration and successor keeps different loop
        // exits distinct while merging identical tails of cleanup chains.
        let mut pending = Vec::new();
        for registration in exited.into_iter().rev() {
            if let Some(entry) = self.entries.get(&(registration, next)) {
                next = *entry;
                continue;
            }
            let entry = codegen
                .module
                .context
                .append_basic_block(codegen.llvm_function, "defer.entry")?;
            self.entries.insert((registration, next), entry);
            pending.push(Pending {
                registration,
                on_return,
                entry,
                next,
            });
            next = entry;
        }
        self.pending.extend(pending.into_iter().rev());
        Ok(next)
    }
}
