use nia_ast::{
    Expr, ExprKind, Item, ItemKind, PathSegmentKind, Stmt, StmtKind, TypeKind, TypePathSegment,
    TypeRef, UsingGroupItem, UsingHostSegment, UsingItem, UsingName, UsingSelector,
};
use nia_ast_walk::{Visitor, walk_expr, walk_generic_params, walk_item, walk_stmt, walk_type};
use nia_imports::{ModuleMap, ModuleRootSegment, ResolvedModuleDeclaration, Visibility};
use nia_item_tree::{ActiveModuleItemTree, ItemTreeNodeKind};
use nia_symbol::{SymbolId, SymbolMap};

pub(crate) fn collect_used_modules(
    item_tree: &ActiveModuleItemTree,
    module_map: &ModuleMap,
) -> UsedModuleCollection {
    let mut packages = Vec::new();
    let mut paths = Vec::new();
    let local_module_names = item_tree
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemTreeNodeKind::Module(module) => Some(module.name),
            _ => None,
        })
        .collect::<Vec<_>>();
    let using_aliases = module_using_aliases(item_tree, module_map, &local_module_names);
    let explicit_imports =
        module_explicit_imports(item_tree, module_map, &local_module_names, &using_aliases);
    let mut used_aliases = Vec::new();
    for item in item_tree.items.iter() {
        let ItemTreeNodeKind::Using(using) = &item.kind else {
            continue;
        };
        let mut using_paths = Vec::new();
        used_aliases.extend(collect_using_modules(
            &using.host,
            &using.selector,
            module_map,
            &local_module_names,
            &using_aliases,
            &mut packages,
            &mut using_paths,
        ));
        // A re-export publishes the module's names and providers; it uses
        // nothing itself. Its providers load when a demand of an importer
        // needs them, never because the re-exporting module was processed.
        if item.vis != Visibility::Private {
            for path in &mut using_paths {
                if path.processing() == UsedModulePathProcessing::IfImportHasEffects {
                    *path = path.with_processing(UsedModulePathProcessing::Never);
                }
            }
        }
        paths.extend(using_paths);
    }
    let mut collector = QualifiedPathModuleCollector {
        module_map,
        local_module_names: &local_module_names,
        using_aliases: &using_aliases,
        used_aliases: &mut used_aliases,
        packages: &mut packages,
        paths: &mut paths,
    };
    for item in item_tree.items.iter() {
        collector.visit_item(item);
    }
    packages.sort();
    packages.dedup();
    paths.sort();
    paths.dedup();
    used_aliases.sort();
    used_aliases.dedup();
    for path in &paths {
        if let UsedModulePath::Package { package, .. } = path {
            packages.push(*package);
        }
    }
    packages.sort();
    packages.dedup();
    UsedModuleCollection {
        package_roots: packages,
        used_module_paths: paths,
        explicit_imports,
        used_aliases,
    }
}

struct QualifiedPathModuleCollector<'a> {
    module_map: &'a ModuleMap,
    local_module_names: &'a [SymbolId],
    using_aliases: &'a SymbolMap<UsedModulePath>,
    used_aliases: &'a mut Vec<SymbolId>,
    packages: &'a mut Vec<SymbolId>,
    paths: &'a mut Vec<UsedModulePath>,
}

impl QualifiedPathModuleCollector<'_> {
    fn walk_non_path_expr<'ast>(&mut self, expr: &'ast Expr, pending: &mut Vec<&'ast Expr>) {
        match &expr.kind {
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::Assign { lhs, rhs, .. } => {
                pending.push(rhs);
                pending.push(lhs);
            }
            ExprKind::Unary { expr, .. }
            | ExprKind::OptionalSome { expr }
            | ExprKind::ErrorOk { expr }
            | ExprKind::ErrorErr { expr }
            | ExprKind::Try { expr } => pending.push(expr),
            ExprKind::Cast { expr, ty } => {
                self.visit_type(ty);
                pending.push(expr);
            }
            _ => walk_expr(self, expr),
        }
    }

    fn collect_using(&mut self, using: &UsingItem) {
        self.used_aliases.extend(collect_using_modules(
            &using.host,
            &using.selector,
            self.module_map,
            self.local_module_names,
            self.using_aliases,
            self.packages,
            self.paths,
        ));
    }

    fn collect_path_segments(&mut self, segments: Vec<SymbolId>) {
        self.collect_path_segments_with_processing(
            segments,
            UsedModulePathProcessing::IfSelectedItem,
        );
    }

    fn collect_path_segments_with_processing(
        &mut self,
        segments: Vec<SymbolId>,
        processing: UsedModulePathProcessing,
    ) {
        let Some((first, rest)) = segments.split_first() else {
            return;
        };
        if let Some(alias) = self.using_aliases.get(first) {
            self.used_aliases.push(*first);
            self.paths
                .push(alias.with_appended_segments_with_processing_mode(rest, false, processing));
            return;
        }
        let processing = if processing == UsedModulePathProcessing::IfSelectedItem {
            UsedModulePathProcessing::Always
        } else {
            processing
        };
        // A declared child shadows a package of the same name, and its bare
        // path means the same as `self::`.
        if self.local_module_names.contains(first) {
            self.paths.push(UsedModulePath::Local {
                segments,
                include_declared_children: false,
                processing,
            });
        } else if self.module_map.contains_root(*first) {
            self.packages.push(*first);
            self.paths.push(UsedModulePath::Package {
                package: *first,
                segments: rest.to_vec(),
                include_declared_children: false,
                processing,
            });
        }
    }

    fn collect_rooted_path_segments(
        &mut self,
        root: PathSegmentKind,
        segments: Vec<SymbolId>,
        processing: UsedModulePathProcessing,
    ) {
        let path = match root {
            PathSegmentKind::Root => UsedModulePath::Root {
                segments,
                include_declared_children: false,
                processing,
            },
            PathSegmentKind::Super => UsedModulePath::ParentRelative {
                segments,
                include_declared_children: false,
                processing,
            },
            PathSegmentKind::SelfValue => UsedModulePath::Local {
                segments,
                include_declared_children: false,
                processing,
            },
            PathSegmentKind::Name(name) => {
                let mut named_segments = Vec::with_capacity(segments.len() + 1);
                named_segments.push(name);
                named_segments.extend(segments);
                self.collect_path_segments_with_processing(named_segments, processing);
                return;
            }
        };
        self.paths.push(path);
    }

    fn collect_expr_path(&mut self, expr: &Expr) -> bool {
        let Some((root, segments)) = expr_qualified_segments(expr) else {
            return false;
        };
        self.collect_qualified_path(root, segments);
        true
    }

    fn collect_type_path(&mut self, segments: &[nia_ast::TypePathSegment]) {
        let Some((root, segments)) = type_qualified_segments(segments) else {
            return;
        };
        self.collect_qualified_path(root, segments);
    }

    fn collect_qualified_path(&mut self, root: Option<PathSegmentKind>, segments: Vec<SymbolId>) {
        if let Some(root) = root {
            self.collect_rooted_path_segments(root, segments, UsedModulePathProcessing::Always);
        } else {
            self.collect_path_segments(segments);
        }
    }
}

pub(crate) fn module_using_aliases(
    item_tree: &ActiveModuleItemTree,
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
) -> SymbolMap<UsedModulePath> {
    let mut aliases: SymbolMap<UsedModulePath> = SymbolMap::default();
    let mut packages = Vec::new();
    for item in item_tree.items.iter() {
        let ItemTreeNodeKind::Using(using) = &item.kind else {
            continue;
        };
        if !using.host.is_empty()
            && let Some((first, rest)) = using.host.split_first()
            && let Some(first_name) = using_host_segment_name(first)
            && let Some(alias) = aliases.get(&first_name).cloned()
        {
            let root =
                alias.with_appended_segments_with_processing(&host_segments(rest), false, false);
            collect_selector_aliases_from_path(root, &using.selector, &mut aliases);
            continue;
        }
        collect_using_aliases(
            &using.host,
            &using.selector,
            module_map,
            local_module_names,
            &mut packages,
            &mut aliases,
        );
    }
    aliases
}

impl<'ast> Visitor<'ast> for QualifiedPathModuleCollector<'_> {
    fn visit_function(&mut self, function: &'ast nia_ast::FunctionItem) {
        self.visit_function_with_optional_body(function, true);
    }

    fn visit_item(&mut self, item: &'ast Item) {
        let ItemKind::Extend(extend) = &item.kind else {
            walk_item(self, item);
            return;
        };
        walk_generic_params(self, &extend.generics);
        self.visit_type(&extend.target);
        if let Some(trait_ref) = &extend.trait_ref {
            self.visit_type(trait_ref);
        }
        nia_ast_walk::walk_where_clause(self, &extend.where_clause);
        for associated_type in &extend.associated_types {
            self.visit_type(&associated_type.ty);
        }
        for associated_value in &extend.associated_values {
            if let Some(ty) = &associated_value.binding.ty {
                self.visit_type(ty);
            }
            if let Some(value) = &associated_value.binding.value {
                self.visit_expr(value);
            }
        }
        for method in &extend.methods {
            self.visit_extend_method(extend, &method.function);
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let StmtKind::Using(using) = &stmt.kind {
            let path_start = self.paths.len();
            self.collect_using(using);
            for path in &mut self.paths[path_start..] {
                *path = path.with_processing(UsedModulePathProcessing::Always);
            }
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        let mut pending = vec![expr];
        while let Some(expr) = pending.pop() {
            if let ExprKind::Call { callee, args } = &expr.kind
                && self.collect_expr_path(callee)
            {
                pending.extend(args.iter().rev());
                continue;
            }
            if self.collect_expr_path(expr) {
                continue;
            }
            match &expr.kind {
                ExprKind::Call { callee, args } => {
                    pending.extend(args.iter().rev());
                    pending.push(callee);
                }
                ExprKind::Qualified { lhs, .. }
                | ExprKind::Field { lhs, .. }
                | ExprKind::TupleField { lhs, .. } => pending.push(lhs),
                _ => self.walk_non_path_expr(expr, &mut pending),
            }
        }
    }

    fn visit_type(&mut self, ty: &'ast TypeRef) {
        if let TypeKind::Path { segments } = &ty.kind {
            self.collect_type_path(segments);
        }
        // `walk_type` visits generic arguments recursively. Visiting them
        // above as well made each nested generic type get traversed twice,
        // doubling the work at every nesting level.
        walk_type(self, ty);
    }
}

impl QualifiedPathModuleCollector<'_> {
    fn visit_function_with_optional_body(
        &mut self,
        function: &nia_ast::FunctionItem,
        visit_body: bool,
    ) {
        self.visit_function_signature(function);
        if visit_body && let Some(body) = &function.body {
            self.visit_block(body);
        }
    }

    fn visit_extend_method(
        &mut self,
        _extend: &nia_ast::ExtendItem,
        function: &nia_ast::FunctionItem,
    ) {
        self.visit_function_signature(function);
        if let Some(body) = &function.body {
            self.visit_block(body);
        }
    }

    fn visit_function_signature(&mut self, function: &nia_ast::FunctionItem) {
        walk_generic_params(self, &function.generics);
        nia_ast_walk::walk_where_clause(self, &function.where_clause);
        for param in &function.params {
            if let Some(ty) = &param.ty {
                self.visit_type(ty);
            }
        }
        if let Some(return_type) = &function.return_type {
            self.visit_type(return_type);
        }
    }
}

fn expr_qualified_segments(expr: &Expr) -> Option<(Option<PathSegmentKind>, Vec<SymbolId>)> {
    fn collect(expr: &Expr, segments: &mut Vec<SymbolId>) -> Option<Option<PathSegmentKind>> {
        match &expr.kind {
            ExprKind::Ident(name) => {
                segments.push(*name);
                Some(None)
            }
            ExprKind::PathRoot(PathSegmentKind::Name(name)) => {
                segments.push(*name);
                Some(None)
            }
            ExprKind::Qualified { lhs, name, .. } => {
                let root = collect(lhs, segments)?;
                segments.push(*name);
                Some(root)
            }
            ExprKind::PathRoot(root) => Some(Some(*root)),
            _ => None,
        }
    }

    let mut segments = Vec::new();
    let root = collect(expr, &mut segments)?;
    Some((root, segments))
}

fn type_qualified_segments(
    path: &[nia_ast::TypePathSegment],
) -> Option<(Option<PathSegmentKind>, Vec<SymbolId>)> {
    let (first, rest) = path.split_first()?;
    let mut segments = Vec::with_capacity(path.len());
    let root = match first.kind {
        PathSegmentKind::Name(name) => {
            segments.push(name);
            None
        }
        root => Some(root),
    };
    segments.extend(rest.iter().filter_map(type_path_segment_name));
    Some((root, segments))
}

/// Collects the module paths a `using` selects. A host that starts with
/// another import's name uses that import, whose name is returned.
fn collect_using_modules(
    host: &[nia_ast::UsingHostSegment],
    selector: &UsingSelector,
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
    aliases: &SymbolMap<UsedModulePath>,
    packages: &mut Vec<SymbolId>,
    paths: &mut Vec<UsedModulePath>,
) -> Option<SymbolId> {
    if host.is_empty() {
        collect_root_group_modules(selector, module_map, local_module_names, packages, paths);
        return None;
    }
    if let Some((first, rest)) = host.split_first()
        && let Some(first_name) = using_host_segment_name(first)
        && let Some(alias) = aliases.get(&first_name)
    {
        let host_path =
            alias.with_appended_segments_with_processing(&host_segments(rest), false, false);
        collect_selector_modules_from_path(host_path, selector, paths);
        return Some(first_name);
    }
    let root = UsedModuleRoot::from_host(host, module_map, local_module_names, packages)?;
    collect_selector_modules(root, selector, paths);
    None
}

fn collect_using_aliases(
    host: &[nia_ast::UsingHostSegment],
    selector: &UsingSelector,
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
    packages: &mut Vec<SymbolId>,
    aliases: &mut SymbolMap<UsedModulePath>,
) {
    if host.is_empty() {
        return;
    }
    let Some(root) = UsedModuleRoot::from_host(host, module_map, local_module_names, packages)
    else {
        return;
    };
    collect_selector_aliases(root, selector, aliases);
}

fn collect_selector_aliases(
    used_root: UsedModuleRoot,
    selector: &UsingSelector,
    aliases: &mut SymbolMap<UsedModulePath>,
) {
    match selector {
        UsingSelector::SelfName => {
            if let Some(name) = used_root.last_segment_name() {
                insert_using_alias(aliases, name, used_root.path(&[], false, false));
            }
        }
        UsingSelector::Wildcard { .. } => {}
        UsingSelector::Single(name) => {
            insert_using_alias(
                aliases,
                name.alias.unwrap_or(name.name),
                used_root.path(std::slice::from_ref(&name.name), false, false),
            );
        }
        UsingSelector::Group(items) => {
            for item in items {
                collect_group_item_aliases(&used_root, item, aliases);
            }
        }
    }
}

fn collect_selector_aliases_from_path(
    host_path: UsedModulePath,
    selector: &UsingSelector,
    aliases: &mut SymbolMap<UsedModulePath>,
) {
    match selector {
        UsingSelector::SelfName => {
            if let Some(name) = host_path.last_segment_name() {
                insert_using_alias(aliases, name, host_path);
            }
        }
        UsingSelector::Wildcard { .. } => {}
        UsingSelector::Single(name) => {
            insert_using_alias(
                aliases,
                name.alias.unwrap_or(name.name),
                host_path.with_appended_segments_with_processing(
                    std::slice::from_ref(&name.name),
                    false,
                    false,
                ),
            );
        }
        UsingSelector::Group(items) => {
            for item in items {
                collect_group_item_aliases_from_path(&host_path, item, aliases);
            }
        }
    }
}

fn collect_group_item_aliases(
    root: &UsedModuleRoot,
    item: &UsingGroupItem,
    aliases: &mut SymbolMap<UsedModulePath>,
) {
    match item {
        UsingGroupItem::Name(name) => {
            insert_using_alias(
                aliases,
                name.alias.unwrap_or(name.name),
                root.path(std::slice::from_ref(&name.name), false, false),
            );
        }
        UsingGroupItem::Nested { host, selector } => {
            let nested_root = root_with_extra(root, &host_segments(host));
            collect_selector_aliases(nested_root, selector, aliases);
        }
    }
}

fn collect_group_item_aliases_from_path(
    root: &UsedModulePath,
    item: &UsingGroupItem,
    aliases: &mut SymbolMap<UsedModulePath>,
) {
    match item {
        UsingGroupItem::Name(name) => {
            insert_using_alias(
                aliases,
                name.alias.unwrap_or(name.name),
                root.with_appended_segments_with_processing(
                    std::slice::from_ref(&name.name),
                    false,
                    false,
                ),
            );
        }
        UsingGroupItem::Nested { host, selector } => {
            let nested =
                root.with_appended_segments_with_processing(&host_segments(host), false, false);
            collect_selector_aliases_from_path(nested, selector, aliases);
        }
    }
}

fn insert_using_alias(
    aliases: &mut SymbolMap<UsedModulePath>,
    name: SymbolId,
    path: UsedModulePath,
) {
    aliases.entry(name).or_insert(path);
}

pub(crate) fn using_host_path(
    host: &[nia_ast::UsingHostSegment],
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
    aliases: &SymbolMap<UsedModulePath>,
) -> Option<UsedModulePath> {
    let first = host.first()?;
    if let Some(first_name) = using_host_segment_name(first)
        && let Some(alias) = aliases.get(&first_name)
    {
        return Some(alias.with_appended_segments_with_processing_mode(
            &host_segments(&host[1..]),
            false,
            UsedModulePathProcessing::IfSelectedItem,
        ));
    }
    let mut packages = Vec::new();
    let root = UsedModuleRoot::from_host(host, module_map, local_module_names, &mut packages)?;
    Some(root.path(&[], false, true))
}

fn module_explicit_imports(
    item_tree: &ActiveModuleItemTree,
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
    aliases: &SymbolMap<UsedModulePath>,
) -> Vec<ExplicitUsingImport> {
    let mut imports = Vec::new();
    for item in item_tree.items.iter() {
        let ItemTreeNodeKind::Using(using) = &item.kind else {
            continue;
        };
        if item.vis != Visibility::Private {
            continue;
        }
        collect_explicit_imports_from_using(
            using,
            module_map,
            local_module_names,
            aliases,
            &mut imports,
        );
    }
    imports
}

fn collect_explicit_imports_from_using(
    using: &UsingItem,
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
    aliases: &SymbolMap<UsedModulePath>,
    imports: &mut Vec<ExplicitUsingImport>,
) {
    if using.host.is_empty() {
        let UsingSelector::Group(items) = &using.selector else {
            return;
        };
        for item in items {
            collect_explicit_imports_from_root_group_item(
                item,
                module_map,
                local_module_names,
                imports,
            );
        }
        return;
    }
    let Some(host_path) = using_host_path(&using.host, module_map, local_module_names, aliases)
    else {
        return;
    };
    collect_explicit_imports_from_selector(&using.host, host_path, &using.selector, imports);
}

fn collect_explicit_imports_from_root_group_item(
    item: &UsingGroupItem,
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
    imports: &mut Vec<ExplicitUsingImport>,
) {
    match item {
        UsingGroupItem::Name(name) => {
            if !local_module_names.contains(&name.name) && module_map.contains_root(name.name) {
                imports.push(ExplicitUsingImport {
                    name_span: using_name_span(name),
                    alias: name.alias.unwrap_or(name.name),
                    path: UsedModulePath::Package {
                        package: name.name,
                        segments: Vec::new(),
                        include_declared_children: false,
                        processing: UsedModulePathProcessing::Never,
                    },
                });
            }
        }
        UsingGroupItem::Nested { host, selector } => {
            let aliases = SymbolMap::default();
            let Some(host_path) = using_host_path(host, module_map, local_module_names, &aliases)
            else {
                return;
            };
            collect_explicit_imports_from_selector(host, host_path, selector, imports);
        }
    }
}

fn collect_explicit_imports_from_selector(
    host: &[UsingHostSegment],
    host_path: UsedModulePath,
    selector: &UsingSelector,
    imports: &mut Vec<ExplicitUsingImport>,
) {
    match selector {
        UsingSelector::SelfName => {
            if let (Some(alias), Some(segment)) = (host_path.last_segment_name(), host.last()) {
                imports.push(ExplicitUsingImport {
                    name_span: segment.span,
                    alias,
                    path: host_path,
                });
            }
        }
        UsingSelector::Wildcard { .. } => {}
        UsingSelector::Single(name) => {
            imports.push(ExplicitUsingImport {
                name_span: using_name_span(name),
                alias: name.alias.unwrap_or(name.name),
                path: host_path.with_appended_segments_with_processing_mode(
                    std::slice::from_ref(&name.name),
                    false,
                    UsedModulePathProcessing::Never,
                ),
            });
        }
        UsingSelector::Group(items) => {
            for item in items {
                collect_explicit_imports_from_group_item(&host_path, item, imports);
            }
        }
    }
}

fn collect_explicit_imports_from_group_item(
    host_path: &UsedModulePath,
    item: &UsingGroupItem,
    imports: &mut Vec<ExplicitUsingImport>,
) {
    match item {
        UsingGroupItem::Name(name) => {
            imports.push(ExplicitUsingImport {
                name_span: using_name_span(name),
                alias: name.alias.unwrap_or(name.name),
                path: host_path.with_appended_segments_with_processing_mode(
                    std::slice::from_ref(&name.name),
                    false,
                    UsedModulePathProcessing::Never,
                ),
            });
        }
        UsingGroupItem::Nested { host, selector } => {
            let nested = host_path.with_appended_segments_with_processing(
                &host_segments(host),
                false,
                false,
            );
            collect_explicit_imports_from_selector(host, nested, selector, imports);
        }
    }
}

/// Returns the span of the name a selector exposes: its alias when present.
fn using_name_span(name: &UsingName) -> nia_span::Span {
    name.alias_span.unwrap_or(name.name_span)
}

fn collect_root_group_modules(
    selector: &UsingSelector,
    module_map: &ModuleMap,
    local_module_names: &[SymbolId],
    packages: &mut Vec<SymbolId>,
    paths: &mut Vec<UsedModulePath>,
) {
    let UsingSelector::Group(items) = selector else {
        return;
    };
    for item in items {
        match item {
            UsingGroupItem::Name(name) => {
                if !local_module_names.contains(&name.name) && module_map.contains_root(name.name) {
                    packages.push(name.name);
                    paths.push(UsedModulePath::Package {
                        package: name.name,
                        segments: Vec::new(),
                        include_declared_children: false,
                        processing: UsedModulePathProcessing::Never,
                    });
                }
            }
            UsingGroupItem::Nested { host, selector } => {
                // Nested hosts start from the group's root, never from an
                // import's name.
                _ = collect_using_modules(
                    host,
                    selector,
                    module_map,
                    local_module_names,
                    &SymbolMap::default(),
                    packages,
                    paths,
                );
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModuleDeclarations {
    pub(crate) declarations: Vec<ResolvedModuleDeclaration>,
    pub(crate) package_roots: Vec<SymbolId>,
    pub(crate) used_module_paths: Vec<UsedModulePath>,
    pub(crate) explicit_imports: Vec<ExplicitUsingImport>,
    pub(crate) used_import_aliases: Vec<SymbolId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UsedModuleCollection {
    pub(crate) package_roots: Vec<SymbolId>,
    pub(crate) used_module_paths: Vec<UsedModulePath>,
    pub(crate) explicit_imports: Vec<ExplicitUsingImport>,
    pub(crate) used_aliases: Vec<SymbolId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExplicitUsingImport {
    /// Span of the name (or alias) this selector exposes to the local scope.
    pub(crate) name_span: nia_span::Span,
    pub(crate) alias: SymbolId,
    pub(crate) path: UsedModulePath,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum UsedModulePath {
    Package {
        package: SymbolId,
        segments: Vec<SymbolId>,
        include_declared_children: bool,
        processing: UsedModulePathProcessing,
    },
    Root {
        segments: Vec<SymbolId>,
        include_declared_children: bool,
        processing: UsedModulePathProcessing,
    },
    ParentRelative {
        segments: Vec<SymbolId>,
        include_declared_children: bool,
        processing: UsedModulePathProcessing,
    },
    Local {
        segments: Vec<SymbolId>,
        include_declared_children: bool,
        processing: UsedModulePathProcessing,
    },
}

impl UsedModulePath {
    pub(crate) fn with_processing(&self, processing: UsedModulePathProcessing) -> Self {
        match self {
            UsedModulePath::Package {
                package,
                segments,
                include_declared_children,
                ..
            } => UsedModulePath::Package {
                package: *package,
                segments: segments.clone(),
                include_declared_children: *include_declared_children,
                processing,
            },
            UsedModulePath::Root {
                segments,
                include_declared_children,
                ..
            } => UsedModulePath::Root {
                segments: segments.clone(),
                include_declared_children: *include_declared_children,
                processing,
            },
            UsedModulePath::ParentRelative {
                segments,
                include_declared_children,
                ..
            } => UsedModulePath::ParentRelative {
                segments: segments.clone(),
                include_declared_children: *include_declared_children,
                processing,
            },
            UsedModulePath::Local {
                segments,
                include_declared_children,
                ..
            } => UsedModulePath::Local {
                segments: segments.clone(),
                include_declared_children: *include_declared_children,
                processing,
            },
        }
    }

    pub(crate) fn with_appended_segments(
        &self,
        extra: &[SymbolId],
        include_declared_children: bool,
    ) -> Self {
        self.with_appended_segments_with_processing(extra, include_declared_children, true)
    }

    pub(crate) fn with_appended_segments_with_processing(
        &self,
        extra: &[SymbolId],
        include_declared_children: bool,
        process_used_paths: bool,
    ) -> Self {
        self.with_appended_segments_with_processing_mode(
            extra,
            include_declared_children,
            UsedModulePathProcessing::from_bool(process_used_paths),
        )
    }

    pub(crate) fn with_appended_segments_with_processing_mode(
        &self,
        extra: &[SymbolId],
        include_declared_children: bool,
        processing: UsedModulePathProcessing,
    ) -> Self {
        match self {
            UsedModulePath::Package {
                package, segments, ..
            } => UsedModulePath::Package {
                package: *package,
                segments: joined_segments(segments, extra),
                include_declared_children,
                processing,
            },
            UsedModulePath::Root { segments, .. } => UsedModulePath::Root {
                segments: joined_segments(segments, extra),
                include_declared_children,
                processing,
            },
            UsedModulePath::ParentRelative { segments, .. } => UsedModulePath::ParentRelative {
                segments: joined_segments(segments, extra),
                include_declared_children,
                processing,
            },
            UsedModulePath::Local { segments, .. } => UsedModulePath::Local {
                segments: joined_segments(segments, extra),
                include_declared_children,
                processing,
            },
        }
    }

    pub(crate) fn with_declared_children_and_processing(
        &self,
        include_declared_children: bool,
        process_used_paths: bool,
    ) -> Self {
        self.with_appended_segments_with_processing(
            &[],
            include_declared_children,
            process_used_paths,
        )
    }

    pub(crate) fn segments(&self) -> &[SymbolId] {
        match self {
            UsedModulePath::Package { segments, .. }
            | UsedModulePath::Root { segments, .. }
            | UsedModulePath::ParentRelative { segments, .. }
            | UsedModulePath::Local { segments, .. } => segments,
        }
    }

    pub(crate) fn include_declared_children(&self) -> bool {
        match self {
            UsedModulePath::Package {
                include_declared_children,
                ..
            }
            | UsedModulePath::Root {
                include_declared_children,
                ..
            }
            | UsedModulePath::ParentRelative {
                include_declared_children,
                ..
            }
            | UsedModulePath::Local {
                include_declared_children,
                ..
            } => *include_declared_children,
        }
    }

    pub(crate) fn processing(&self) -> UsedModulePathProcessing {
        match self {
            UsedModulePath::Package { processing, .. }
            | UsedModulePath::Root { processing, .. }
            | UsedModulePath::ParentRelative { processing, .. }
            | UsedModulePath::Local { processing, .. } => processing.clone(),
        }
    }

    pub(crate) fn last_segment_name(&self) -> Option<SymbolId> {
        match self {
            UsedModulePath::Package {
                package, segments, ..
            } => segments.last().cloned().or(Some(*package)),
            UsedModulePath::Root { segments, .. }
            | UsedModulePath::ParentRelative { segments, .. }
            | UsedModulePath::Local { segments, .. } => segments.last().cloned(),
        }
    }

    pub(crate) fn activates_package_facade(&self) -> Option<SymbolId> {
        match self {
            UsedModulePath::Package {
                package,
                segments,
                include_declared_children,
                ..
            } if segments.is_empty() && *include_declared_children => Some(*package),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum UsedModulePathProcessing {
    Never,
    Always,
    IfSelectedItem,
    IfImportHasEffects,
    IfProvidesTraitMethod {
        target_type_name: Option<SymbolId>,
        associated_name: Option<SymbolId>,
    },
}

impl UsedModulePathProcessing {
    fn from_bool(process_used_paths: bool) -> Self {
        if process_used_paths {
            Self::Always
        } else {
            Self::Never
        }
    }

    pub(crate) fn is_provider_demand(&self) -> bool {
        matches!(self, Self::IfProvidesTraitMethod { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UsedModuleRoot {
    Package {
        package: SymbolId,
        base: Vec<SymbolId>,
    },
    Root {
        base: Vec<SymbolId>,
    },
    ParentRelative {
        base: Vec<SymbolId>,
    },
    Local {
        base: Vec<SymbolId>,
    },
}

impl UsedModuleRoot {
    fn from_host(
        host: &[UsingHostSegment],
        module_map: &ModuleMap,
        local_module_names: &[SymbolId],
        packages: &mut Vec<SymbolId>,
    ) -> Option<Self> {
        let first = host.first()?;
        match module_root_segment_from_path_segment(first.kind) {
            ModuleRootSegment::Current => {
                return Some(Self::Local {
                    base: host_segments(&host[1..]),
                });
            }
            ModuleRootSegment::Parent => {
                return Some(Self::ParentRelative {
                    base: host_segments(&host[1..]),
                });
            }
            ModuleRootSegment::Root => {
                return Some(Self::Root {
                    base: host_segments(&host[1..]),
                });
            }
            ModuleRootSegment::Named(name) => {
                if local_module_names.contains(&name) {
                    return Some(Self::Local {
                        base: host_segments(host),
                    });
                }
                if module_map.contains_root(name) {
                    packages.push(name);
                    return Some(Self::Package {
                        package: name,
                        base: host_segments(&host[1..]),
                    });
                }
            }
        }
        Some(Self::Local {
            base: host_segments(host),
        })
    }

    fn path(
        &self,
        extra: &[SymbolId],
        include_declared_children: bool,
        process_used_paths: bool,
    ) -> UsedModulePath {
        self.path_with_processing_mode(
            extra,
            include_declared_children,
            UsedModulePathProcessing::from_bool(process_used_paths),
        )
    }

    fn path_with_processing_mode(
        &self,
        extra: &[SymbolId],
        include_declared_children: bool,
        processing: UsedModulePathProcessing,
    ) -> UsedModulePath {
        match self {
            UsedModuleRoot::Package { package, base } => UsedModulePath::Package {
                package: *package,
                segments: joined_segments(base, extra),
                include_declared_children,
                processing,
            },
            UsedModuleRoot::Root { base } => UsedModulePath::Root {
                segments: joined_segments(base, extra),
                include_declared_children,
                processing,
            },
            UsedModuleRoot::ParentRelative { base } => UsedModulePath::ParentRelative {
                segments: joined_segments(base, extra),
                include_declared_children,
                processing,
            },
            UsedModuleRoot::Local { base } => UsedModulePath::Local {
                segments: joined_segments(base, extra),
                include_declared_children,
                processing,
            },
        }
    }

    fn last_segment_name(&self) -> Option<SymbolId> {
        match self {
            UsedModuleRoot::Package { package, base } => {
                Some(base.last().copied().unwrap_or(*package))
            }
            UsedModuleRoot::Root { base }
            | UsedModuleRoot::ParentRelative { base }
            | UsedModuleRoot::Local { base } => base.last().cloned(),
        }
    }
}

fn module_root_segment_from_path_segment(kind: PathSegmentKind) -> ModuleRootSegment {
    match kind {
        PathSegmentKind::SelfValue => ModuleRootSegment::Current,
        PathSegmentKind::Super => ModuleRootSegment::Parent,
        PathSegmentKind::Root => ModuleRootSegment::Root,
        PathSegmentKind::Name(name) => ModuleRootSegment::Named(name),
    }
}

fn collect_selector_modules(
    used_root: UsedModuleRoot,
    selector: &UsingSelector,
    paths: &mut Vec<UsedModulePath>,
) {
    match selector {
        UsingSelector::SelfName => {
            paths.push(used_root.path_with_processing_mode(
                &[],
                false,
                UsedModulePathProcessing::IfImportHasEffects,
            ));
        }
        UsingSelector::Wildcard { .. } => {
            paths.push(used_root.path(&[], true, true));
        }
        UsingSelector::Single(name) => {
            paths.push(used_root.path(std::slice::from_ref(&name.name), false, false));
        }
        UsingSelector::Group(items) => {
            for item in items {
                collect_group_item_modules(&used_root, item, paths);
            }
        }
    }
}

fn collect_selector_modules_from_path(
    host_path: UsedModulePath,
    selector: &UsingSelector,
    paths: &mut Vec<UsedModulePath>,
) {
    match selector {
        UsingSelector::SelfName => {
            paths.push(host_path.with_appended_segments_with_processing_mode(
                &[],
                false,
                UsedModulePathProcessing::IfImportHasEffects,
            ));
        }
        UsingSelector::Wildcard { .. } => {
            paths.push(host_path.with_declared_children_and_processing(true, true));
        }
        UsingSelector::Single(name) => {
            paths.push(host_path.with_appended_segments_with_processing_mode(
                std::slice::from_ref(&name.name),
                false,
                UsedModulePathProcessing::Never,
            ));
        }
        UsingSelector::Group(items) => {
            for item in items {
                collect_group_item_modules_from_path(&host_path, item, paths);
            }
        }
    }
}

fn collect_group_item_modules(
    root: &UsedModuleRoot,
    item: &UsingGroupItem,
    paths: &mut Vec<UsedModulePath>,
) {
    match item {
        UsingGroupItem::Name(name) => {
            paths.push(root.path(std::slice::from_ref(&name.name), false, false));
        }
        UsingGroupItem::Nested { host, selector } => {
            let nested_root = root_with_extra(root, &host_segments(host));
            collect_selector_modules(nested_root, selector, paths);
        }
    }
}

fn collect_group_item_modules_from_path(
    root: &UsedModulePath,
    item: &UsingGroupItem,
    paths: &mut Vec<UsedModulePath>,
) {
    match item {
        UsingGroupItem::Name(name) => {
            paths.push(root.with_appended_segments_with_processing_mode(
                std::slice::from_ref(&name.name),
                false,
                UsedModulePathProcessing::Never,
            ));
        }
        UsingGroupItem::Nested { host, selector } => {
            let nested =
                root.with_appended_segments_with_processing(&host_segments(host), false, false);
            collect_selector_modules_from_path(nested, selector, paths);
        }
    }
}

fn root_with_extra(root: &UsedModuleRoot, extra: &[SymbolId]) -> UsedModuleRoot {
    match root {
        UsedModuleRoot::Package { package, base } => UsedModuleRoot::Package {
            package: *package,
            base: joined_segments(base, extra),
        },
        UsedModuleRoot::Root { base } => UsedModuleRoot::Root {
            base: joined_segments(base, extra),
        },
        UsedModuleRoot::ParentRelative { base } => UsedModuleRoot::ParentRelative {
            base: joined_segments(base, extra),
        },
        UsedModuleRoot::Local { base } => UsedModuleRoot::Local {
            base: joined_segments(base, extra),
        },
    }
}

pub(crate) fn host_segments(host: &[UsingHostSegment]) -> Vec<SymbolId> {
    host.iter().filter_map(using_host_segment_name).collect()
}

fn using_host_segment_name(segment: &UsingHostSegment) -> Option<SymbolId> {
    match segment.kind {
        PathSegmentKind::Name(name) => Some(name),
        PathSegmentKind::Root | PathSegmentKind::Super | PathSegmentKind::SelfValue => None,
    }
}

fn type_path_segment_name(segment: &TypePathSegment) -> Option<SymbolId> {
    match segment.kind {
        PathSegmentKind::Name(name) => Some(name),
        PathSegmentKind::Root | PathSegmentKind::Super | PathSegmentKind::SelfValue => None,
    }
}

pub(crate) fn joined_segments(base: &[SymbolId], extra: &[SymbolId]) -> Vec<SymbolId> {
    let mut segments = Vec::with_capacity(base.len() + extra.len());
    segments.extend_from_slice(base);
    segments.extend_from_slice(extra);
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_generic_types_collect_each_path_once() {
        let depth = 10;
        let source = format!(
            "type Nested = {}root::types::Leaf{};",
            "root::types::Box[".repeat(depth),
            "]".repeat(depth),
        );
        let (module, errors) = nia_parser::parse_module(&source);
        assert!(errors.is_empty(), "{errors:?}");

        let mut paths = Vec::new();
        QualifiedPathModuleCollector {
            module_map: &ModuleMap::new(),
            local_module_names: &[],
            using_aliases: &SymbolMap::default(),
            used_aliases: &mut Vec::new(),
            packages: &mut Vec::new(),
            paths: &mut paths,
        }
        .visit_item(&module.items[0]);

        // Module discovery deduplicates paths after visiting them. Count them
        // here so a redundant traversal cannot hide behind that deduplication.
        assert_eq!(paths.len(), depth + 1);
    }
}
