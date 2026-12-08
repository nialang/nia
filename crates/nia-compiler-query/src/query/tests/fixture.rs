// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn intern_child(
    graph: &mut ModuleGraph,
    parent: ModuleId,
    child_name: &str,
    visibility: nia_ids::Visibility,
) -> ModuleId {
    let child = sym(child_name);
    graph
        .intern_declared_child(parent, &child, visibility, Span::default())
        .expect("intern child module")
}

fn intern_shallow_child(
    graph: &mut ModuleGraph,
    parent: ModuleId,
    child_name: &str,
    visibility: nia_ids::Visibility,
) -> ModuleId {
    let child = sym(child_name);
    graph
        .intern_declared_child_with_processing(
            parent,
            &child,
            visibility,
            Span::default(),
            false,
            false,
        )
        .expect("intern shallow child module")
}

pub(super) struct LoadedProgramFixture {
    pub(super) graph: ModuleGraph,
    pub(super) modules: Vec<LoadedModule>,
    pub(super) sources: nia_source::SourceDatabase,
}

impl LoadedProgramFixture {
    pub(super) fn new(entry_path: &str, source: &str) -> Self {
        let sources = nia_source::SourceDatabase::new();
        let graph = ModuleGraph::with_source_table(
            SourcePath::new(entry_path),
            Arc::new(test_symbols()),
            sources.source_table(),
        )
        .expect("create module graph");
        let entry_id = graph.entry();
        Self {
            graph,
            modules: vec![loaded_module_in(
                &sources,
                entry_id,
                SourcePath::new(entry_path),
                source,
                SourceRevision::INITIAL,
            )],
            sources,
        }
    }

    pub(super) fn entry_id(&self) -> ModuleId {
        self.graph.entry()
    }

    pub(super) fn add_child(
        &mut self,
        parent: ModuleId,
        child_name: &str,
        path: &str,
        source: &str,
    ) -> ModuleId {
        self.add_child_with_visibility(
            parent,
            child_name,
            nia_ids::Visibility::Public,
            path,
            source,
        )
    }

    pub(super) fn add_child_with_visibility(
        &mut self,
        parent: ModuleId,
        child_name: &str,
        visibility: nia_ids::Visibility,
        path: &str,
        source: &str,
    ) -> ModuleId {
        let module_id = intern_child(&mut self.graph, parent, child_name, visibility);
        self.modules.push(loaded_module_in(
            &self.sources,
            module_id,
            SourcePath::new(path),
            source,
            SourceRevision::INITIAL,
        ));
        module_id
    }

    pub(super) fn add_shallow_child(
        &mut self,
        parent: ModuleId,
        child_name: &str,
        path: &str,
        source: &str,
    ) -> ModuleId {
        let module_id = intern_shallow_child(
            &mut self.graph,
            parent,
            child_name,
            nia_ids::Visibility::Public,
        );
        self.modules.push(loaded_module_in(
            &self.sources,
            module_id,
            SourcePath::new(path),
            source,
            SourceRevision::INITIAL,
        ));
        module_id
    }

    fn add_child_with_source_path(
        &mut self,
        parent: ModuleId,
        child_name: &str,
        visibility: nia_ids::Visibility,
        path: SourcePath,
        source: &str,
    ) -> ModuleId {
        let module_id = self
            .graph
            .intern_declared_child_with_source_path(
                parent,
                &sym(child_name),
                visibility,
                Span::default(),
                path.clone(),
            )
            .expect("intern child source path");
        self.modules.push(loaded_module_in(
            &self.sources,
            module_id,
            path,
            source,
            SourceRevision::INITIAL,
        ));
        module_id
    }

    /// Adds a std package whose `builtin` module holds `source`, for a
    /// program that implements builtin traits: their implementations are
    /// checked against the std declarations.
    pub(super) fn add_std_builtin(&mut self, source: &str) -> ModuleId {
        let std_root_path = SourcePath::with_identity("std/root.nia", "toolchain:/std/root.nia");
        let std_root = self
            .graph
            .intern_package_root(&nia_symbol::known::STD, std_root_path.clone())
            .expect("intern std package root");
        self.modules.push(loaded_module_in(
            &self.sources,
            std_root,
            std_root_path,
            "pub module builtin;",
            SourceRevision::INITIAL,
        ));
        self.add_child_with_source_path(
            std_root,
            "builtin",
            nia_ids::Visibility::Public,
            SourcePath::with_identity("std/builtin.nia", "toolchain:/std/builtin.nia"),
            source,
        )
    }

    pub(super) fn add_freestanding_runtime(&mut self, source: &str) -> ModuleId {
        self.add_freestanding_runtime_for_target(
            source,
            TargetConfig::host().expect("tests run on a maintained host"),
        )
    }

    fn add_freestanding_runtime_for_target(
        &mut self,
        source: &str,
        target: TargetConfig,
    ) -> ModuleId {
        let runtime_root_path =
            SourcePath::with_identity("runtime/root.nia", "toolchain:/runtime/root.nia");
        let runtime_root = self
            .graph
            .intern_runtime_package_root(runtime_root_path.clone())
            .expect("intern runtime package root");
        self.modules.push(loaded_module_in(
            &self.sources,
            runtime_root,
            runtime_root_path,
            "",
            SourceRevision::INITIAL,
        ));
        let start_path =
            SourcePath::with_identity("runtime/start.nia", "toolchain:/runtime/start.nia");
        let start = self
            .graph
            .intern_declared_child_with_source_path(
                runtime_root,
                &sym("start"),
                nia_ids::Visibility::PublicRoot,
                Span::default(),
                start_path.clone(),
            )
            .expect("intern runtime start");
        self.modules.push(loaded_module_in(
            &self.sources,
            start,
            start_path,
            "pub(root) module freestanding;",
            SourceRevision::INITIAL,
        ));
        let platform = target.os().name();
        let architecture = target.arch().name();
        let implementation_path =
            format!("runtime/start/freestanding/{platform}/{architecture}.nia");
        let freestanding = self.add_child_with_source_path(
            start,
            "freestanding",
            nia_ids::Visibility::PublicRoot,
            SourcePath::with_identity(
                "runtime/start/freestanding.nia",
                "toolchain:/runtime/start/freestanding.nia",
            ),
            &format!("pub(root) module {platform};"),
        );
        let platform_module = self.add_child_with_source_path(
            freestanding,
            platform,
            nia_ids::Visibility::PublicRoot,
            SourcePath::with_identity(
                format!("runtime/start/freestanding/{platform}.nia"),
                format!("toolchain:/runtime/start/freestanding/{platform}.nia"),
            ),
            &format!("pub(root) module {architecture};"),
        );
        let implementation = self.add_child_with_source_path(
            platform_module,
            architecture,
            nia_ids::Visibility::PublicRoot,
            SourcePath::with_identity(
                implementation_path.clone(),
                format!("toolchain:/{implementation_path}"),
            ),
            source,
        );
        // The loader binds the runtime's `program` dependency through the
        // module map; this hand-built graph binds it directly.
        let program = self.graph.entry();
        self.graph
            .bind_package_alias(implementation, sym("program"), program);
        self.graph.mark_executable_root_subtree(start);
        implementation
    }

    pub(super) fn update_module_source(
        &mut self,
        module_id: ModuleId,
        source: &str,
        revision: SourceRevision,
    ) {
        let module = self
            .modules
            .iter_mut()
            .find(|module| module.id == module_id)
            .expect("fixture module");
        *module = loaded_module_in(
            &self.sources,
            module_id,
            module.path.clone(),
            source,
            revision,
        );
    }

    pub(super) fn update_module_path(&mut self, module_id: ModuleId, path: &str) {
        let module = self
            .modules
            .iter_mut()
            .find(|module| module.id == module_id)
            .expect("fixture module");
        *module = loaded_module_in(
            &self.sources,
            module_id,
            SourcePath::new(path),
            &module.source_text,
            module.source_version.revision,
        );
    }

    /// Records that `module_id` sees the trait implementations of `provider`,
    /// as the loader does after an owner-package search finds them.
    pub(super) fn add_trait_impl_provider(&mut self, module_id: ModuleId, provider: ModuleId) {
        self.graph.add_trait_impl_dependency(module_id, provider);
    }

    /// Makes every fixture module's trait implementations visible to every
    /// other one. Fixtures bypass the loader, whose owner-package search adds
    /// these edges from body-check demands; a fixture is one package, so the
    /// search would find all of them.
    pub(super) fn connect_trait_impl_providers(&mut self) {
        let modules = self
            .modules
            .iter()
            .map(|module| module.id)
            .collect::<Vec<_>>();
        for &module in &modules {
            for &provider in &modules {
                if module != provider {
                    self.graph.add_trait_impl_dependency(module, provider);
                }
            }
        }
    }

    pub(super) fn program(&self) -> LoadedProgram {
        LoadedProgram {
            graph: self.graph.clone().into(),
            provider_fact_revision: crate::ProviderFactRevision::default(),
            symbols: test_symbols(),
            target: TargetConfig::host().expect("tests run on a maintained host"),
            cpu_features: nia_target::CpuFeatures::baseline(
                TargetConfig::host().expect("tests run on a maintained host"),
            ),
            profile: nia_target_config::BuildProfile::Debug,
            compilation_mode: nia_target_config::CompilationMode::Normal,
            runtime: RuntimeSpec::Bare,
            toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint::current(),
            modules: self.modules.clone(),
            diagnostics: Vec::new(),
        }
    }

    pub(super) fn freestanding_program(&self) -> LoadedProgram {
        self.freestanding_program_with_runtime(
            "using program; pub extern fun _start() () { _ = &program::main; }",
        )
    }

    pub(super) fn freestanding_program_with_runtime(&self, source: &str) -> LoadedProgram {
        self.freestanding_program_with_target(
            source,
            TargetConfig::host().expect("tests run on a maintained host"),
        )
    }

    pub(super) fn freestanding_program_with_target(
        &self,
        source: &str,
        target: TargetConfig,
    ) -> LoadedProgram {
        let mut fixture = Self {
            graph: self.graph.clone(),
            modules: self.modules.clone(),
            sources: self.sources.clone(),
        };
        fixture.add_freestanding_runtime_for_target(source, target);
        let mut program = fixture.program();
        program.target = target;
        program.cpu_features = nia_target::CpuFeatures::baseline(target);
        program.runtime = RuntimeSpec::source_from_package(
            &nia_toolchain::ToolchainPackage::new("runtime", "runtime", "root.nia"),
            &target,
            [],
        )
        .expect("target freestanding runtime");
        program
    }

    pub(super) fn database(&self) -> CompilerDatabase {
        CompilerDatabase::new(CompileRequest::new(self.program()))
    }
}

pub(super) fn loaded_module(id: ModuleId, path: &str, source: &str) -> LoadedModule {
    let sources = nia_source::SourceDatabase::new();
    loaded_module_in(
        &sources,
        id,
        SourcePath::new(path),
        source,
        SourceRevision::INITIAL,
    )
}

pub(super) fn test_freestanding_runtime() -> RuntimeSpec {
    RuntimeSpec::source_from_package(
        &nia_toolchain::ToolchainPackage::new("runtime", "runtime", "root.nia"),
        &TargetConfig::host().expect("tests run on a maintained host"),
        [],
    )
    .expect("host test runtime")
}

fn loaded_module_in(
    sources: &nia_source::SourceDatabase,
    id: ModuleId,
    path: SourcePath,
    source: &str,
    revision: SourceRevision,
) -> LoadedModule {
    let source_id = sources
        .id_for_path(&path)
        .expect("allocate fixture source id");
    let mut module = loaded_module_with_source_version(
        id,
        path.as_str(),
        source,
        SourceVersion {
            id: source_id,
            revision,
        },
    );
    module.path = path.clone();
    module.source_identity = path.identity();
    module
}

pub(super) fn loaded_module_with_source_version(
    id: ModuleId,
    path: &str,
    source: &str,
    source_version: SourceVersion,
) -> LoadedModule {
    let lowered = nia_parser::parse_versioned(source, Some(source_version), test_symbols());
    let (module, parse_errors, origins) = (lowered.module, lowered.errors, lowered.origins);
    assert!(parse_errors.is_empty(), "{parse_errors:?}");
    let item_tree = ModuleItemTree::from_module(&module);
    let active_item_tree = item_tree.all_items_active();
    let provider_summary =
        nia_provider_summary::ProviderSummary::from_active_item_tree(&active_item_tree);
    LoadedModule {
        id,
        path: SourcePath::new(path),
        source_identity: SourcePath::new(path).identity(),
        source_version,
        source_text: Arc::from(source),
        item_tree: item_tree.clone(),
        active_item_tree,
        provider_summary,
        parse_errors,
        using_imports: Vec::new(),
        origins,
    }
}
