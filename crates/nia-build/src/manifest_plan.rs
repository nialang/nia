// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration for packages whose entire build is declared in nia.toml.

use std::io;

use nia_compat::build_names::INTERNAL_TEST_COMPILE_STEP_PREFIX;
use nia_package_metadata::{ArtifactKind, ArtifactRuntime};

use crate::{
    ActionKey, ActionKind, ActionResourceClass, ArtifactConfiguration, ArtifactKey,
    BuildInvocation, BuildPlan, BuildPlanDraft, BuildStepSelection, CommandAction,
    CommandCachePolicy, CommandEnvironmentPolicy, CommandProgram, CommandStdin, CompilationMode,
    LogicalPath, LogicalPathRoot, ModuleKey, PackageKey, PlanAction, PlanArtifact,
    PlanArtifactKind, PlanModule, PlanPackage, PlanPackageSource, PlanStep, Runtime, StepKey,
    StepVisibility,
};

pub(super) fn configure(invocation: &BuildInvocation) -> io::Result<BuildPlan> {
    let root = PackageKey::root();
    let host = *invocation.toolchain.host_target();
    let target = *invocation.toolchain.artifact_target();
    let configuration = ArtifactConfiguration::default();
    let mut draft = BuildPlanDraft {
        root_package: root.clone(),
        packages: vec![PlanPackage {
            key: root.clone(),
            source: PlanPackageSource::Local(String::new()),
        }],
        host_target: host,
        artifact_target: target,
        modules: Vec::new(),
        artifacts: Vec::new(),
        actions: Vec::new(),
        steps: Vec::new(),
        default_step: None,
        selected_step: None,
    };
    let mut main = Vec::new();
    let mut all = Vec::new();
    let mut tests = Vec::new();
    if let Some(path) = &invocation.manifest_library {
        let module = add_module(&mut draft, invocation, "library", path)?;
        let step = add_step(
            &mut draft,
            "library",
            StepVisibility::Public,
            ActionKind::CompilerCheck {
                module,
                target,
                runtime: Runtime::Bare,
                mode: CompilationMode::Normal,
                configuration: configuration.clone(),
            },
            Vec::new(),
        )?;
        all.push(step.clone());
        main.push(step);
    }

    for item in &invocation.manifest_artifacts {
        let module = add_module(&mut draft, invocation, &item.name, &item.path)?;
        let artifact = ArtifactKey::new(root.clone(), &item.name).map_err(invalid)?;
        let runtime = match item.runtime {
            ArtifactRuntime::Bare => Runtime::Bare,
            ArtifactRuntime::Freestanding => Runtime::Freestanding,
        };
        let is_test = item.kind == ArtifactKind::Test;
        let compile_target = if is_test { host } else { target };
        let extension = compile_target.executable_extension();
        let output = if extension.is_empty() {
            item.name.clone()
        } else {
            format!("{}.{extension}", item.name)
        };
        draft.artifacts.push(PlanArtifact {
            key: artifact.clone(),
            root_module: module,
            kind: PlanArtifactKind::Executable,
            output: LogicalPath::new(LogicalPathRoot::Build, &output).map_err(invalid)?,
            runtime,
            mode: if is_test {
                CompilationMode::Test
            } else {
                CompilationMode::Normal
            },
            configuration: configuration.clone(),
        });
        let (emit_name, visibility) = if is_test {
            (
                format!("{INTERNAL_TEST_COMPILE_STEP_PREFIX}{}.compile", item.name),
                StepVisibility::Internal,
            )
        } else {
            (item.name.clone(), StepVisibility::Public)
        };
        let emit = add_step(
            &mut draft,
            &emit_name,
            visibility,
            ActionKind::CompilerEmit {
                artifact: artifact.clone(),
                target: compile_target,
                static_archives: Vec::new(),
                configuration: configuration.clone(),
            },
            Vec::new(),
        )?;
        if is_test {
            let command = run_command(&root, artifact, true)?;
            let suite = add_step(
                &mut draft,
                &item.name,
                StepVisibility::Public,
                ActionKind::TestExecutable(command),
                vec![emit],
            )?;
            tests.push(suite.clone());
            all.push(suite);
        } else {
            if target == host {
                let command = run_command(&root, artifact, false)?;
                add_step(
                    &mut draft,
                    &format!("run-{}", item.name),
                    StepVisibility::Public,
                    ActionKind::RunExecutable(command),
                    vec![emit.clone()],
                )?;
            }
            all.push(emit.clone());
            main.push(emit);
        }
    }

    if !tests.is_empty() {
        add_step(
            &mut draft,
            "test",
            StepVisibility::Public,
            ActionKind::Aggregate,
            tests,
        )?;
    }
    if !main.is_empty() {
        let default = add_step(
            &mut draft,
            "main",
            StepVisibility::Public,
            ActionKind::Aggregate,
            main,
        )?;
        draft.default_step = Some(default);
    }
    if !all.is_empty() {
        add_step(
            &mut draft,
            "all",
            StepVisibility::Public,
            ActionKind::Aggregate,
            all,
        )?;
    }
    draft.selected_step = match &invocation.step {
        BuildStepSelection::List => None,
        BuildStepSelection::Default => draft.default_step.clone(),
        BuildStepSelection::Named(name) => Some(
            draft
                .steps
                .iter()
                .find(|step| step.visibility == StepVisibility::Public && step.key.name() == name)
                .map(|step| step.key.clone())
                .ok_or_else(|| invalid(format!("unknown build step `{name}`")))?,
        ),
    };
    BuildPlan::freeze(draft).map_err(invalid)
}

fn add_module(
    draft: &mut BuildPlanDraft,
    invocation: &BuildInvocation,
    name: &str,
    path: &str,
) -> io::Result<ModuleKey> {
    let root = &draft.root_package;
    let key = ModuleKey::new(root.clone(), name).map_err(invalid)?;
    draft.modules.push(PlanModule {
        key: key.clone(),
        root_source: LogicalPath::new(LogicalPathRoot::Package(root.clone()), path)
            .map_err(invalid)?,
        optimization: invocation.optimization,
        imports: Vec::new(),
    });
    Ok(key)
}

fn add_step(
    draft: &mut BuildPlanDraft,
    name: &str,
    visibility: StepVisibility,
    kind: ActionKind,
    dependencies: Vec<StepKey>,
) -> io::Result<StepKey> {
    let root = &draft.root_package;
    let key = StepKey::new(root.clone(), name).map_err(invalid)?;
    let action = ActionKey::new(root.clone(), name).map_err(invalid)?;
    draft.actions.push(PlanAction {
        key: action.clone(),
        kind,
    });
    draft.steps.push(PlanStep {
        key: key.clone(),
        visibility,
        action,
        dependencies,
    });
    Ok(key)
}

fn run_command(
    root: &PackageKey,
    artifact: ArtifactKey,
    is_test: bool,
) -> io::Result<CommandAction> {
    let (resource_class, cache_policy) = if is_test {
        (
            ActionResourceClass::Cpu,
            CommandCachePolicy::SuccessfulTests,
        )
    } else {
        (
            ActionResourceClass::Conservative,
            CommandCachePolicy::Uncacheable,
        )
    };
    Ok(CommandAction {
        resource_class,
        environment_policy: CommandEnvironmentPolicy::Inherit,
        cache_policy,
        stdin: CommandStdin::Null,
        program: CommandProgram::Path(
            LogicalPath::new(LogicalPathRoot::Artifact(artifact), "").map_err(invalid)?,
        ),
        arguments: Vec::new(),
        working_directory: LogicalPath::new(LogicalPathRoot::Package(root.clone()), "")
            .map_err(invalid)?,
        environment: Vec::new(),
        inputs: Vec::new(),
        outputs: Vec::new(),
    })
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}
