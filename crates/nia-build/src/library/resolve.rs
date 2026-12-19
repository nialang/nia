// SPDX-License-Identifier: GPL-3.0-or-later
//! Validate physical package routes separately from logical binding ownership.
use super::{
    Binding, Dependency, Imports, Location, bundled_dependency_index, validate_dependency_edge,
};
use nia_driver::{ModuleMap, SourcePath};
use nia_package_metadata::library::{Import, Library, Linkage, library_binding_module_name, query};
use nia_target::TargetConfig;
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(test)]
mod tests;

#[derive(Default)]
struct Resolver {
    nodes: BTreeMap<String, Dependency>,
    aliases: BTreeMap<String, String>,
    active: BTreeSet<String>,
    visits: usize,
}

impl Imports {
    pub fn resolve(
        map: &mut ModuleMap,
        plugins: Vec<(String, SourcePath)>,
        target: TargetConfig,
    ) -> Result<Self, String> {
        let mut resolver = Resolver::default();
        let mut roots = map
            .root_bindings_mut()
            .filter(|(_, path)| is_index(Path::new(path.as_str())))
            .map(|(name, path)| (name.to_owned(), PathBuf::from(path.as_str())))
            .collect::<Vec<_>>();
        if roots.is_empty() && plugins.is_empty() {
            return Ok(Self(Vec::new()));
        }
        // Direct mappings own the canonical path regardless of map iteration order.
        roots.sort();
        let mut linked = Vec::new();
        for (name, path) in roots {
            let import = open(&path, target)?;
            resolver.register(&name, &path, &name, &import, Binding::Linked, true)?;
            linked.push((name, path, import));
        }
        for (name, path, import) in linked {
            resolver.walk(&import, &path, &name)?;
        }
        for (name, path) in plugins {
            if map.get(&name).is_some() || resolver.aliases.contains_key(&name) {
                return Err(format!("duplicate plugin module `{name}`"));
            }
            let path = PathBuf::from(path.as_str());
            if !is_index(&path) {
                return Err("--plugin requires a .nialib index".into());
            }
            let import = open(&path, target)?;
            if import.library.linkage() != Linkage::Shared {
                return Err(format!(
                    "--plugin requires a shared library: {}",
                    path.display()
                ));
            }
            resolver.register(&name, &path, &name, &import, Binding::Plugin, true)?;
        }
        resolver.finish(map)
    }
}

fn is_index(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "nialib")
}

fn open(path: &Path, target: TargetConfig) -> Result<Arc<Import>, String> {
    Library::open(path, target)
        .map(Arc::new)
        .map_err(|error| format!("{}: {error}", path.display()))
}

impl Resolver {
    fn register(
        &mut self,
        name: &str,
        path: &Path,
        route: &str,
        import: &Arc<Import>,
        binding: Binding,
        declared: bool,
    ) -> Result<(), String> {
        let identity = import.library.identity();
        let location = Location {
            index: path.to_owned(),
            route: route.to_owned(),
        };
        let node = match self.nodes.entry(identity.clone()) {
            Entry::Vacant(entry) => entry.insert(Dependency {
                module_name: name.to_owned(),
                aliases: BTreeSet::new(),
                path: SourcePath::with_identity(
                    path.to_string_lossy(),
                    format!("@nialib/{identity}/bindings.nia"),
                ),
                primary: location,
                copies: Vec::new(),
                import: Arc::clone(import),
                binding,
                declared,
            }),
            Entry::Occupied(entry) => {
                let previous = entry.into_mut();
                if declared && previous.declared {
                    return Err(format!(
                        "duplicate native library {identity} mapped by modules `{}` and `{name}`",
                        previous.module_name
                    ));
                }
                if previous.import.index_fingerprint() != import.index_fingerprint() {
                    return Err(format!(
                        "conflicting native library {identity} is supplied through routes `{}` and `{route}`",
                        previous.primary.route
                    ));
                }
                if previous.binding != binding {
                    return Err(format!(
                        "native library {identity} is mapped as both a linked dependency and a plugin"
                    ));
                }
                previous.copies.push(location);
                previous
            }
        };
        if let Some(previous) = self.aliases.insert(name.to_owned(), identity.clone())
            && previous != identity
        {
            return Err(format!(
                "library dependency alias `{name}` resolves to both {previous} and {identity}"
            ));
        }
        node.aliases.insert(name.to_owned());
        Ok(())
    }

    // Equal parent indexes describe relative paths. Their children must still
    // be opened under each containing directory, including direct mappings.
    fn walk(&mut self, import: &Import, index: &Path, route: &str) -> Result<(), String> {
        let root = index.parent().ok_or("library index has no package root")?;
        let identity = import.library.identity();
        self.active.insert(identity.clone());
        for edge in import.dependencies() {
            let child_route = format!("{route} -> {}", edge.alias);
            if self.active.contains(&edge.identity) {
                return Err(format!(
                    "cyclic native library dependency closure at `{child_route}`"
                ));
            }
            if self.active.len() > query::MAX_DEPENDENCY_DEPTH {
                return Err(format!(
                    "native library dependency closure exceeds the nesting limit at `{child_route}`"
                ));
            }
            if self.visits >= query::MAX_DEPENDENCY_VISITS {
                return Err(format!(
                    "native library dependency closure exceeds the visit limit at `{child_route}`"
                ));
            }
            self.visits += 1;
            let context = |error: String| format!("dependency `{child_route}`: {error}");
            let path = bundled_dependency_index(root, &edge.index_path).map_err(context)?;
            let child = open(&path, import.library.target).map_err(context)?;
            validate_dependency_edge(edge, &child.library).map_err(context)?;
            self.register(
                &edge.alias,
                &path,
                &child_route,
                &child,
                Binding::Linked,
                false,
            )?;
            self.walk(&child, &path, &child_route)?;
        }
        self.active.remove(&identity);
        Ok(())
    }

    fn finish(mut self, map: &mut ModuleMap) -> Result<Imports, String> {
        // Previously registered aliases all point to the same canonical file.
        // Bind only after every route and namespace collision has been checked.
        for (identity, node) in &self.nodes {
            for name in &node.aliases {
                if map.get(name).is_some() && !(node.declared && *name == node.module_name) {
                    return Err(format!(
                        "library dependency alias `{name}` conflicts with an existing source module"
                    ));
                }
            }
            let name = library_binding_module_name(identity);
            if let Some(previous) = self.aliases.insert(name.clone(), identity.clone()) {
                if previous != *identity {
                    return Err(format!(
                        "generated native library module `{name}` collides between {previous} and {identity}"
                    ));
                }
            } else if map.get(&name).is_some() {
                return Err(format!(
                    "source module `{name}` conflicts with a generated native library module"
                ));
            }
        }
        let mut resolved = map.clone();
        for (name, identity) in self.aliases {
            resolved.try_insert(name, self.nodes[&identity].path.clone())?;
        }
        let imports = Self::link_order(self.nodes)?;
        *map = resolved;
        Ok(imports)
    }

    fn link_order(mut nodes: BTreeMap<String, Dependency>) -> Result<Imports, String> {
        // Freeze the parent-before-child link order once per resolution.
        let mut parents = nodes
            .keys()
            .map(|id| (id.clone(), 0usize))
            .collect::<BTreeMap<_, _>>();
        for node in nodes
            .values()
            .filter(|node| node.binding == Binding::Linked)
        {
            for edge in node.import.dependencies() {
                *parents
                    .get_mut(&edge.identity)
                    .ok_or("missing native dependency graph node")? += 1;
            }
        }
        let mut ready = parents
            .iter()
            .filter_map(|(id, count)| (*count == 0).then_some(id.clone()))
            .collect::<BTreeSet<_>>();
        let mut ordered = Vec::with_capacity(nodes.len());
        while let Some(identity) = ready.pop_first() {
            let node = nodes
                .remove(&identity)
                .ok_or("missing native dependency graph node")?;
            if node.binding == Binding::Linked {
                for edge in node.import.dependencies() {
                    let count = parents
                        .get_mut(&edge.identity)
                        .ok_or("missing native dependency graph node")?;
                    *count -= 1;
                    if *count == 0 {
                        ready.insert(edge.identity.clone());
                    }
                }
            }
            ordered.push(node);
        }
        if !nodes.is_empty() {
            return Err("cyclic native library dependency closure".into());
        }
        Ok(Imports(ordered))
    }
}
