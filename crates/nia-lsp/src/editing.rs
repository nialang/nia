// SPDX-License-Identifier: GPL-3.0-or-later
//! Completion and signature help for the current source revision.

use std::{collections::BTreeMap, path::Path};

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionTextEdit,
    Documentation, InlayHint, InlayHintKind, ParameterInformation, ParameterLabel, Position, Range,
    SignatureHelp, SignatureInformation, TextEdit,
};
use nia_defs::DefKind;
use nia_lexer::{LosslessTokenKind, TokenKind, tokenize_lossless};
use nia_span::Span;
use nia_syntax::{GreenNode, SyntaxKind, SyntaxTree};
use nia_ty::PrimitiveTy;

use crate::analysis::{Analysis, File, Symbol};
use crate::completion::{Candidate, DocumentationSource};
use crate::workspace::Cancellation;

pub(crate) struct MemberCompletion {
    dot: usize,
    replace: Span,
    cursor: usize,
}

impl MemberCompletion {
    pub(crate) fn at(source: &str, cursor: usize) -> Option<Self> {
        let start = name_start(source, cursor);
        let before = source[..start].trim_end_matches([' ', '\t']);
        let dot = before.strip_suffix('.')?.len();
        if before[..dot].ends_with('.') || inside_literal_or_comment(source, cursor) {
            return None;
        }
        let end = cursor
            + source[cursor..]
                .bytes()
                .take_while(|&byte| is_name_byte(byte))
                .count();
        Some(Self {
            dot,
            replace: Span::new(start, end),
            cursor,
        })
    }

    pub(crate) fn without_member_name(&self, source: &str) -> String {
        let mut text = source.to_owned();
        text.replace_range(self.replace.start..self.replace.end, "");
        text
    }

    pub(crate) fn receiver(&self, file: &File) -> Option<Span> {
        field_receiver(member_at_dot(file.syntax().tree.green_root(), self.dot)?)
    }

    pub(crate) fn omitted(&self, file: &File) -> Option<Span> {
        let node = member_at_dot(file.syntax().tree.green_root(), self.dot)?;
        (node.kind() == &SyntaxKind::OmittedMemberExpr).then(|| node.token_span())?
    }

    pub(crate) fn prefix<'a>(&self, source: &'a str) -> &'a str {
        &source[self.replace.start..self.cursor]
    }

    pub(crate) fn replacement(&self) -> Span {
        self.replace
    }

    pub(crate) fn items(
        &self,
        source: &str,
        lines: &crate::document::Lines,
        mut candidates: Vec<Candidate>,
    ) -> Vec<Candidate> {
        let prefix = self.prefix(source);
        let range = lines.range(source, self.replace);
        candidates.sort_unstable_by(|left, right| left.label.cmp(&right.label));
        candidates
            .into_iter()
            .filter(|item| item.label.starts_with(prefix))
            .map(|mut item| {
                item.text_edit = Some(CompletionTextEdit::Edit(TextEdit::new(
                    range,
                    item.label.clone(),
                )));
                item
            })
            .collect()
    }
}

fn member_at_dot(node: &GreenNode, dot: usize) -> Option<&GreenNode> {
    if matches!(
        node.kind(),
        SyntaxKind::FieldExpr | SyntaxKind::TupleFieldExpr | SyntaxKind::OmittedMemberExpr
    ) && node
        .token(&TokenKind::Dot)
        .is_some_and(|token| token.span().start == dot)
    {
        return Some(node);
    }
    node.child_nodes()
        .find(|child| child.span().start <= dot && dot < child.span().end)
        .and_then(|child| member_at_dot(child, dot))
}

fn field_receiver(node: &GreenNode) -> Option<Span> {
    node.child_nodes()
        .find(|child| child.kind().is_expr())?
        .token_span()
}

pub(crate) fn field_accesses(node: &GreenNode, visit: &mut impl FnMut(Span, Span)) {
    for child in node.child_nodes() {
        field_accesses(child, visit);
    }
    if node.kind() == &SyntaxKind::FieldExpr
        && let Some(name) = node.token(&TokenKind::Ident)
        && let Some(receiver) = field_receiver(node)
    {
        visit(name.span(), receiver);
    }
}

pub(crate) fn call_target(call: &GreenNode) -> Option<(Span, bool)> {
    let mut callee = call.child_nodes().find(|child| child.kind().is_expr())?;
    while callee.kind() == &SyntaxKind::BracketExpr {
        callee = callee.child_nodes().find(|child| child.kind().is_expr())?;
    }
    match callee.kind() {
        SyntaxKind::NameExpr
        | SyntaxKind::FieldExpr
        | SyntaxKind::QualifiedExpr
        | SyntaxKind::OmittedMemberExpr => Some((
            callee.token(&TokenKind::Ident)?.span(),
            callee.kind() == &SyntaxKind::FieldExpr,
        )),
        _ => None,
    }
}

pub(crate) fn method_call_at(node: &GreenNode, offset: usize) -> Option<Span> {
    if node.kind() == &SyntaxKind::CallExpr
        && let Some((name, true)) = call_target(node)
        && name.start <= offset
        && offset < name.end
    {
        return node.token_span();
    }
    node.child_nodes()
        .find(|child| child.span().start <= offset && offset < child.span().end)
        .and_then(|child| method_call_at(child, offset))
}

impl Analysis {
    pub(crate) fn inlay_hints(
        &self,
        path: &Path,
        range: Range,
        cancel: &Cancellation,
    ) -> Option<Vec<InlayHint>> {
        let file = self.file(path)?;
        let start = file.lines.offset(&file.text, range.start)?;
        let end = file.lines.offset(&file.text, range.end)?;
        let syntax = file.syntax();
        let mut pending = vec![syntax.tree.green_root()];
        let mut hints = Vec::new();
        while let Some(node) = pending.pop() {
            cancel.check().ok()?;
            let span = node.span();
            if span.end <= start || span.start >= end {
                continue;
            }
            pending.extend(node.child_nodes());
            if !matches!(
                node.kind(),
                SyntaxKind::CallExpr | SyntaxKind::LetStmt | SyntaxKind::ForStmt
            ) || syntax
                .errors
                .iter()
                .any(|error| span.start <= error.span.start && error.span.start < span.end)
            {
                continue;
            }
            if node.kind() != &SyntaxKind::CallExpr {
                if !node.child_nodes().any(|child| child.kind().is_type())
                    && let Some(pattern) =
                        node.child_nodes().find(|child| child.kind().is_pattern())
                {
                    let mut patterns = vec![pattern];
                    while let Some(pattern) = patterns.pop() {
                        cancel.check().ok()?;
                        patterns.extend(pattern.child_nodes());
                        if pattern.kind() == &SyntaxKind::BindPattern
                            && let Some(name) = pattern.token(&TokenKind::Ident)
                            && (start..end).contains(&name.span().end)
                            && let Some(label) = self.local_type_hint(file, name.span())
                        {
                            hints.push(InlayHint {
                                position: file.lines.position(&file.text, name.span().end),
                                label: format!(": {label}").into(),
                                kind: Some(InlayHintKind::TYPE),
                                text_edits: None,
                                tooltip: None,
                                padding_left: None,
                                padding_right: None,
                                data: None,
                            });
                        }
                    }
                }
                continue;
            }
            let Some(arguments) = node.child(&SyntaxKind::ArgList) else {
                continue;
            };
            let Some((callee, method)) = call_target(node) else {
                continue;
            };
            let Some(parameters) = self
                .symbol_at_offset(file, callee.start)
                .and_then(|symbol| self.callable_declaration(symbol))
                .and_then(|callable| callable.function.child(&SyntaxKind::ParamList))
            else {
                continue;
            };
            let parameters = parameters.child_nodes().filter(|param| {
                param.kind() == &SyntaxKind::Param
                    && !(method && param.token(&TokenKind::SelfValue).is_some())
            });
            let arguments = arguments
                .child_nodes()
                .filter(|argument| argument.kind().is_expr());
            hints.extend(
                arguments
                    .zip(parameters)
                    .filter_map(|(argument, parameter)| {
                        let span = argument.token_span()?;
                        let name = parameter.token(&TokenKind::Ident)?.text();
                        if span.start < start
                            || span.start >= end
                            || &file.text[span.start..span.end] == name
                        {
                            return None;
                        }
                        Some(InlayHint {
                            position: file.lines.position(&file.text, span.start),
                            label: format!("{name}:").into(),
                            kind: Some(InlayHintKind::PARAMETER),
                            text_edits: None,
                            tooltip: None,
                            padding_left: None,
                            padding_right: Some(true),
                            data: None,
                        })
                    }),
            );
        }
        hints.sort_by_key(|hint| hint.position);
        Some(hints)
    }

    pub(crate) fn complete(&self, path: &Path, position: Position) -> Option<Vec<Candidate>> {
        let file = self.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        let start = name_start(&file.text, offset);
        let end = offset
            + file.text[offset..]
                .bytes()
                .take_while(|&byte| is_name_byte(byte))
                .count();
        let prefix = &file.text[start..offset];
        let (qualifier, before) = qualifier(&file.text, start);
        if file.text[..before].trim_end().ends_with('.') {
            return Some(Vec::new());
        }
        if inside_literal_or_comment(&file.text, offset) {
            return Some(Vec::new());
        }
        let root = file.syntax().tree.green_root();
        let replacement = Span::new(start, end);
        let range = file.lines.range(&file.text, replacement);
        if qualifier.is_empty()
            && let Some((literal, used)) = initializer_field_site(root, replacement)
            && let Some(mut fields) = self.initializer_fields(file, literal)
        {
            fields.retain(|item| {
                item.label.starts_with(prefix) && !used.contains(&item.label.as_str())
            });
            fields.sort_unstable_by(|left, right| left.label.cmp(&right.label));
            for item in &mut fields {
                item.text_edit = Some(CompletionTextEdit::Edit(TextEdit::new(
                    range,
                    item.label.clone(),
                )));
            }
            return Some(fields);
        }
        let context = CompletionContext::at(root, start);
        let mut candidates = BTreeMap::new();
        let using = root.child_nodes().any(|item| {
            item.span().start <= before
                && before <= item.span().end
                && contextual_using(item, before)
        });
        let names = if let Some(qualified) =
            self.complete_namespace(file, Span::new(start, start), &qualifier, prefix, using)
        {
            qualified
        } else {
            self.names(file, start, &qualifier)
                .ok()?
                .into_iter()
                .map(|name| (name, None))
                .collect()
        };
        for (name, declaration) in names {
            if context.type_only
                && name.kind.is_some_and(|kind| {
                    !matches!(
                        kind,
                        DefKind::Struct
                            | DefKind::Enum
                            | DefKind::Union
                            | DefKind::Trait
                            | DefKind::TypeAlias
                            | DefKind::TraitAssociatedType
                            | DefKind::Module
                    )
                })
            {
                continue;
            }
            candidates.entry(name.name.to_string()).or_insert((
                name.kind.map(completion_kind),
                name.symbol,
                false,
                declaration,
            ));
        }
        if qualifier.is_empty() && (context.type_only || context.type_or_const) {
            for primitive in PrimitiveTy::ALL {
                candidates.entry(primitive.name().to_owned()).or_insert((
                    Some(CompletionItemKind::CLASS),
                    None,
                    false,
                    None,
                ));
            }
        }
        if qualifier.is_empty() {
            for (name, kind) in context.parameters {
                if context.type_only == (kind == CompletionItemKind::TYPE_PARAMETER)
                    || context.type_or_const
                {
                    candidates.insert(name.to_owned(), (Some(kind), None, true, None));
                }
            }
        }
        if qualifier.is_empty() && !context.type_only {
            for name in self.local_names(file, start)? {
                candidates.insert(
                    name.to_string(),
                    (Some(CompletionItemKind::VARIABLE), None, true, None),
                );
            }
        }
        Some(
            candidates
                .into_iter()
                .filter_map(|(name, (kind, symbol, local, declaration))| {
                    if !name.starts_with(prefix) {
                        return None;
                    }
                    let sort_text = format!("{}:{name}", u8::from(!local));
                    let mut item = completion_item(name, kind, range);
                    item.sort_text = Some(sort_text);
                    if let Some((detail, docs)) = declaration {
                        item.detail = Some(detail);
                        item.docs = docs;
                    } else if let Some(symbol) = symbol {
                        self.describe_completion(symbol, &mut item);
                    }
                    Some(item)
                })
                .collect(),
        )
    }

    pub(crate) fn signature_help(&self, path: &Path, position: Position) -> Option<SignatureHelp> {
        let file = self.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        let call = call_at(&file.text, offset)?;
        let symbol = self.callee(file, &call)?;
        self.callable_declaration(symbol)?.signature_help(&call)
    }

    pub(crate) fn signature_help_at_call(
        &self,
        path: &Path,
        position: Position,
        cancel: &Cancellation,
    ) -> Option<SignatureHelp> {
        let file = self.file(path)?;
        let offset = file.lines.offset(&file.text, position)?;
        let call = call_at(&file.text, offset)?;
        if let Some(symbol) = self.callee(file, &call) {
            return self.callable_declaration(symbol)?.signature_help(&call);
        }
        let receiver = field_receiver(member_at_dot(file.syntax().tree.green_root(), call.dot?)?)?;
        let name = &file.text[call.name.start..call.name.end];
        self.with_receiver_method(file, receiver, name, cancel, |callable| {
            callable.signature_help(&call)
        })?
    }

    fn callee(&self, file: &File, call: &Call) -> Option<Symbol> {
        if let Some(symbol) = self.symbol_at_offset(file, call.name.start) {
            return Some(symbol);
        }
        if call.dot.is_some() {
            return None;
        }
        let name = &file.text[call.name.start..call.name.end];
        let (qualifier, _) = qualifier(&file.text, call.name.start);
        if qualifier.is_empty()
            && self
                .local_names(file, call.name.start)?
                .iter()
                .any(|local| local.as_ref() == name)
        {
            return None;
        }
        self.names(file, call.name.start, &qualifier)
            .ok()?
            .into_iter()
            .find(|candidate| {
                *candidate.name == *name && candidate.kind == Some(DefKind::Function)
            })?
            .symbol
    }
}

fn contextual_using(mut node: &GreenNode, offset: usize) -> bool {
    loop {
        if matches!(node.kind(), SyntaxKind::UsingDecl | SyntaxKind::UsingStmt) {
            return true;
        }
        let Some(child) = node
            .child_nodes()
            .find(|child| child.span().start <= offset && offset <= child.span().end)
        else {
            return false;
        };
        node = child;
    }
}

impl CallableDeclaration<'_> {
    fn signature_help(&self, call: &Call) -> Option<SignatureHelp> {
        let source = self.source;
        let parameters = self.function.child(&SyntaxKind::ParamList)?;
        let mut params = parameters
            .child_nodes()
            .filter(|node| *node.kind() == SyntaxKind::Param)
            .peekable();
        if call.dot.is_some()
            && params
                .peek()
                .is_some_and(|param| param.token(&TokenKind::SelfValue).is_some())
        {
            params.next();
        }
        let mut info: Vec<_> = params
            .filter_map(|param| param.token_span())
            .map(|span| ParameterInformation {
                label: ParameterLabel::Simple(source[span.start..span.end].to_owned()),
                documentation: None,
            })
            .collect();
        if parameters.token(&TokenKind::Ellipsis).is_some() {
            info.push(ParameterInformation {
                label: ParameterLabel::Simple("...".to_owned()),
                documentation: None,
            });
        }
        let active = (!info.is_empty()).then(|| call.argument.min(info.len() as u32 - 1));
        Some(SignatureHelp {
            signatures: vec![SignatureInformation {
                label: self.signature.to_owned(),
                documentation: self.documentation().map(Documentation::String),
                parameters: Some(info),
                active_parameter: active,
            }],
            active_signature: Some(0),
            active_parameter: active,
        })
    }
}

fn initializer_field_site(root: &GreenNode, name: Span) -> Option<(Span, Vec<&str>)> {
    let mut owner = None;
    let mut node = root;
    loop {
        if let Some(list) = node.child(&SyntaxKind::FieldInitList)
            && list.token(&TokenKind::LBrace)?.span().end <= name.start
            && name.end <= list.token(&TokenKind::RBrace)?.span().start
        {
            owner = Some((node.span(), list));
        }
        let Some(child) = node.child_nodes().find(|child| {
            let span = child.span();
            span.start <= name.start && name.end <= span.end
        }) else {
            break;
        };
        node = child;
    }
    let (literal, list) = owner?;
    let mut used = Vec::new();
    for field in list.child_nodes() {
        if let Some(colon) = field.token(&TokenKind::Colon)
            && colon.span().end <= name.start
            && name.end <= field.span().end
        {
            return None;
        }
        if let Some(token) = field.token(&TokenKind::Ident)
            && token.span() != name
        {
            used.push(token.text());
        }
    }
    Some((literal, used))
}

#[derive(Default)]
struct CompletionContext<'a> {
    type_only: bool,
    type_or_const: bool,
    parameters: Vec<(&'a str, CompletionItemKind)>,
}

impl<'a> CompletionContext<'a> {
    fn at(root: &'a GreenNode, offset: usize) -> Self {
        let mut context = Self::default();
        let mut node = Some(root);
        while let Some(current) = node {
            if current.kind() == &SyntaxKind::TypeOrConstArg {
                // A bare argument path can denote a const as well as a type.
                context.type_only = false;
                context.type_or_const = true;
                break;
            }
            if current.kind().is_type() {
                context.type_only = true;
            } else if current.kind().is_expr() {
                context.type_only = false;
            }
            if let Some(generics) = current.child(&SyntaxKind::GenericParamList) {
                context
                    .parameters
                    .extend(generics.child_nodes().filter_map(|parameter| {
                        if parameter.kind() != &SyntaxKind::GenericParam {
                            return None;
                        }
                        let name = parameter.token(&TokenKind::Ident)?;
                        let kind = if parameter.token(&TokenKind::Colon).is_some() {
                            CompletionItemKind::CONSTANT
                        } else {
                            CompletionItemKind::TYPE_PARAMETER
                        };
                        (name.span().end <= offset).then_some((name.text(), kind))
                    }));
            }
            node = current.child_nodes().find(|child| {
                let span = child.span();
                span.start <= offset && offset < span.end
            });
        }
        context
    }
}

pub(crate) fn completion_item(
    name: String,
    kind: Option<CompletionItemKind>,
    range: lsp_types::Range,
) -> Candidate {
    CompletionItem {
        label: name.clone(),
        kind,
        text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, name))),
        ..CompletionItem::default()
    }
    .into()
}

pub(crate) fn completion_kind(kind: DefKind) -> CompletionItemKind {
    match kind {
        DefKind::Module => CompletionItemKind::MODULE,
        DefKind::Function => CompletionItemKind::FUNCTION,
        DefKind::Global => CompletionItemKind::VARIABLE,
        DefKind::Const => CompletionItemKind::CONSTANT,
        DefKind::Struct | DefKind::Union => CompletionItemKind::STRUCT,
        DefKind::Trait => CompletionItemKind::INTERFACE,
        DefKind::Enum => CompletionItemKind::ENUM,
        DefKind::EnumVariant => CompletionItemKind::ENUM_MEMBER,
        DefKind::StructField | DefKind::UnionField | DefKind::EnumVariantField => {
            CompletionItemKind::FIELD
        }
        DefKind::TraitMethod | DefKind::Method => CompletionItemKind::METHOD,
        DefKind::TraitAssociatedType | DefKind::TypeAlias => CompletionItemKind::CLASS,
    }
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

pub(crate) fn name_span(source: &str, cursor: usize) -> Span {
    let end = cursor
        + source[cursor..]
            .bytes()
            .take_while(|&b| is_name_byte(b))
            .count();
    Span::new(name_start(source, cursor), end)
}

pub(crate) fn incomplete_qualified_name(file: &File, cursor: usize) -> Option<Span> {
    let name = name_span(&file.text, cursor);
    if !file.text[..name.start].trim_end().ends_with("::") {
        return None;
    }
    file.syntax()
        .errors
        .iter()
        .any(|error| {
            error.kind == nia_syntax::ParseErrorKind::ExpectedName
                && error.span.start >= name.start
                && file.text[name.start..error.span.start].trim().is_empty()
        })
        .then_some(name)
}

pub(crate) fn unqualified_completion(
    file: &File,
    position: Position,
) -> Option<(Span, &str, bool)> {
    let offset = file.lines.offset(&file.text, position)?;
    let start = name_start(&file.text, offset);
    let prefix = &file.text[start..offset];
    if prefix.is_empty()
        || qualifier(&file.text, start).1 != start
        || file.text[..start].trim_end().ends_with('.')
        || inside_literal_or_comment(&file.text, offset)
    {
        return None;
    }
    let end = offset
        + file.text[offset..]
            .bytes()
            .take_while(|&byte| is_name_byte(byte))
            .count();
    let root = file.syntax().tree.green_root();
    let span = Span::new(start, end);
    let mut node = root;
    let mut kind = None;
    while let Some(child) = node.child_nodes().find(|child| {
        let inner = child.span();
        inner.start <= start && end <= inner.end
    }) {
        node = child;
        match node.kind() {
            SyntaxKind::NameExpr if node.token_span() == Some(span) => kind = Some(false),
            SyntaxKind::PathType if node.token_span() == Some(span) => kind = Some(true),
            _ => {}
        }
    }
    Some((span, prefix, kind?))
}

fn name_start(source: &str, end: usize) -> usize {
    end - source.as_bytes()[..end]
        .iter()
        .rev()
        .take_while(|&&byte| is_name_byte(byte))
        .count()
}

fn qualifier(source: &str, mut start: usize) -> (Vec<&str>, usize) {
    let mut names = Vec::new();
    while let Some(before) = source[..start].trim_end().strip_suffix("::") {
        let end = before.trim_end().len();
        let next = name_start(source, end);
        if next == end {
            break;
        }
        names.push(&source[next..end]);
        start = next;
    }
    names.reverse();
    (names, start)
}

fn inside_literal_or_comment(source: &str, offset: usize) -> bool {
    tokenize_lossless(source)
        .into_iter()
        .find(|token| token.span.start < offset && offset <= token.span.end)
        .is_some_and(|token| match token.kind {
            LosslessTokenKind::LineComment => true,
            LosslessTokenKind::Token(
                TokenKind::String | TokenKind::ByteString | TokenKind::Char | TokenKind::ByteChar,
            ) => offset < token.span.end,
            LosslessTokenKind::Token(TokenKind::Error(_)) => source[token.span.start..offset]
                .trim_start_matches('b')
                .starts_with(['\'', '"']),
            _ => false,
        })
}

pub(crate) struct CallableDeclaration<'a> {
    tree: &'a SyntaxTree,
    source: &'a str,
    function: &'a GreenNode,
    member: bool,
    trait_implementation: bool,
    start: usize,
    pub(crate) name: &'a str,
    pub(crate) signature: &'a str,
}

impl<'a> CallableDeclaration<'a> {
    pub(crate) fn in_tree(tree: &'a SyntaxTree, declaration: Span) -> Option<Self> {
        let source = tree.source();
        let (function, container, trait_implementation) =
            enclosing_function(tree.green_root(), declaration, None, false)?;
        let name = function.token(&TokenKind::Ident)?.text();
        let start = function.first_token()?.span().start;
        let declaration_start = container
            .and_then(GreenNode::first_token)
            .map_or(start, |token| token.span().start);
        let end = function
            .child(&SyntaxKind::Block)
            .and_then(GreenNode::first_token)
            .map_or_else(
                || function.last_token().map(|token| token.span().end),
                |token| Some(token.span().start),
            )?;
        Some(Self {
            tree,
            source,
            function,
            member: container.is_some_and(|node| node.kind() == &SyntaxKind::Member),
            trait_implementation,
            start: declaration_start,
            name,
            signature: source[start..end].trim().trim_end_matches(';'),
        })
    }

    pub(crate) fn is_trait_implementation(&self) -> bool {
        self.trait_implementation
    }

    pub(crate) fn hierarchy_item(
        &self,
        lines: &crate::document::Lines,
        uri: &lsp_types::Uri,
        name: Span,
        context: &crate::workspace::CallHierarchyContext,
    ) -> Option<lsp_types::CallHierarchyItem> {
        let span = Span::new(self.start, self.function.token_span()?.end);
        Some(lsp_types::CallHierarchyItem {
            name: self.name.to_owned(),
            kind: if self.member {
                lsp_types::SymbolKind::METHOD
            } else {
                lsp_types::SymbolKind::FUNCTION
            },
            tags: None,
            detail: Some(self.signature.to_owned()),
            uri: uri.clone(),
            range: lines.range(self.source, span),
            selection_range: lines.range(self.source, name),
            data: Some(serde_json::json!(context)),
        })
    }

    pub(crate) fn documentation(&self) -> Option<String> {
        self.tree.leading_documentation(self.start)
    }

    pub(crate) fn runtime_body_span(&self) -> Option<Span> {
        if self.function.token(&TokenKind::Const).is_some() {
            return None;
        }
        self.function.child(&SyntaxKind::Block)?.token_span()
    }

    pub(crate) fn documentation_source(
        &self,
        parse: &std::sync::Arc<nia_syntax::Parse>,
    ) -> Option<DocumentationSource> {
        DocumentationSource::new(parse, self.start)
    }

    pub(crate) fn describe_completion(
        &self,
        item: &mut Candidate,
        parse: &std::sync::Arc<nia_syntax::Parse>,
    ) {
        item.detail = Some(self.signature.to_owned());
        item.docs = self.documentation_source(parse);
    }

    pub(crate) fn describe_receiver_completion(
        self,
        item: &mut Candidate,
        parse: &std::sync::Arc<nia_syntax::Parse>,
    ) {
        if let Some(parameters) = self.function.child(&SyntaxKind::ParamList) {
            let mut names: Vec<_> = parameters
                .child_nodes()
                .filter(|param| {
                    param.kind() == &SyntaxKind::Param
                        && param.token(&TokenKind::SelfValue).is_none()
                })
                .map(|param| {
                    param
                        .token(&TokenKind::Ident)
                        .map_or("_", |token| token.text())
                })
                .collect();
            if parameters.token(&TokenKind::Ellipsis).is_some() {
                names.push("...");
            }
            item.label_details = Some(CompletionItemLabelDetails {
                detail: Some(format!("({})", names.join(", "))),
                description: None,
            });
        }
        self.describe_completion(item, parse);
    }
}

fn enclosing_function<'a>(
    node: &'a GreenNode,
    declaration: Span,
    container: Option<&'a GreenNode>,
    trait_implementation: bool,
) -> Option<(&'a GreenNode, Option<&'a GreenNode>, bool)> {
    let span = node.span();
    if declaration.start >= span.end || declaration.end <= span.start {
        return None;
    }
    if *node.kind() == SyntaxKind::FunctionDecl
        && node.token(&TokenKind::Ident).is_some_and(|token| {
            let name = token.span();
            declaration.start <= name.start && name.end <= declaration.end
        })
    {
        return Some((node, container, trait_implementation));
    }
    let container = if matches!(node.kind(), SyntaxKind::Item | SyntaxKind::Member) {
        Some(node)
    } else {
        container
    };
    let trait_implementation = trait_implementation
        || (*node.kind() == SyntaxKind::ExtendDecl && node.token(&TokenKind::Colon).is_some());
    node.child_nodes()
        .find_map(|child| enclosing_function(child, declaration, container, trait_implementation))
}

/// Extracts the declaration containing a resolved name, stopping before its body.
pub(crate) fn declaration_header(tree: &SyntaxTree, name: Span) -> Option<(&str, usize)> {
    let source = tree.source();
    let mut node = tree.green_root();
    let mut wrapper = None;
    loop {
        if matches!(node.kind(), SyntaxKind::Item | SyntaxKind::Member) {
            wrapper = Some(node);
        }
        if node
            .token(&TokenKind::Ident)
            .is_some_and(|token| token.span() == name)
        {
            let start = node.first_token()?.span().start;
            let end = node
                .child_nodes()
                .find(|child| {
                    matches!(
                        child.kind(),
                        SyntaxKind::FieldList
                            | SyntaxKind::VariantList
                            | SyntaxKind::MemberList
                            | SyntaxKind::Block
                    )
                })
                .and_then(GreenNode::first_token)
                .map(|token| token.span().start)
                .or_else(|| node.last_token().map(|token| token.span().end))?;
            let owner = wrapper.filter(|parent| {
                parent
                    .child_nodes()
                    .any(|child| child.span() == node.span())
            });
            let docs = owner
                .and_then(GreenNode::first_token)
                .map_or(start, |token| token.span().start);
            let start = owner
                .and_then(|owner| owner.child(&SyntaxKind::Visibility))
                .and_then(GreenNode::first_token)
                .map_or(start, |token| token.span().start);
            return Some((source[start..end].trim().trim_end_matches(';'), docs));
        }
        node = node
            .child_nodes()
            .find(|child| child.span().start <= name.start && name.end <= child.span().end)?;
    }
}

struct Call {
    name: Span,
    dot: Option<usize>,
    argument: u32,
}

// Unclosed argument lists are recovery regions in the parser. Track delimiters
// on lexer tokens so help survives the first keystroke of a call.
fn call_at(source: &str, cursor: usize) -> Option<Call> {
    use TokenKind::*;
    let tokens: Vec<_> = tokenize_lossless(&source[..cursor])
        .into_iter()
        .filter_map(|token| match token.kind {
            LosslessTokenKind::Token(kind) => Some((kind, token.span)),
            _ => None,
        })
        .collect();
    let mut groups = Vec::new();
    for (index, (kind, _)) in tokens.iter().enumerate() {
        let close = match kind {
            LParen => Some(RParen),
            LBracket => Some(RBracket),
            LBrace => Some(RBrace),
            _ => None,
        };
        if let Some(close) = close {
            groups.push((index, close, 0, false));
        } else if let Some((_, expected, arguments, closure_parameters)) = groups.last_mut() {
            if kind == expected {
                groups.pop();
            } else {
                match kind {
                    Backslash => *closure_parameters = true,
                    ThinArrow => *closure_parameters = false,
                    Comma if !*closure_parameters => *arguments += 1,
                    _ => {}
                }
            }
        }
    }
    for (open, close, argument, _) in groups.into_iter().rev() {
        if close != RParen {
            continue;
        }
        let Some(mut name) = open.checked_sub(1) else {
            continue;
        };
        if tokens[name].0 == RBracket {
            let mut depth = 1;
            while let Some(previous) = name.checked_sub(1) {
                name = previous;
                match tokens[name].0 {
                    RBracket => depth += 1,
                    LBracket => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
            }
            let Some(previous) = name.checked_sub(1) else {
                continue;
            };
            name = previous;
        }
        let (kind, span) = &tokens[name];
        let previous = name.checked_sub(1).map(|index| &tokens[index]);
        if *kind == Ident && !matches!(previous, Some((Fun, _))) {
            return Some(Call {
                name: *span,
                dot: previous
                    .filter(|(kind, _)| *kind == Dot)
                    .map(|(_, span)| span.start),
                argument,
            });
        }
    }
    None
}
