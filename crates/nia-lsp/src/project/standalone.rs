// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds candidate module tree roots for sources outside a package layout.

use std::{collections::HashSet, fs, time::SystemTime};

use nia_compiler_query::{SourceContentFingerprint, source_content_fingerprint};

use super::*;
use crate::workspace::Cancellation;

#[derive(Clone, PartialEq, Eq)]
enum Revision {
    Disk { modified: SystemTime, size: u64 },
    Buffer(SourceContentFingerprint),
}

#[derive(Clone, Default)]
pub(super) struct StandaloneHeaders(HashMap<PathBuf, (Revision, HashSet<String>)>);

impl StandaloneHeaders {
    fn declares(&mut self, path: &Path, name: &str, overlay: Option<&Arc<str>>) -> bool {
        let revision = if let Some(text) = overlay {
            Some(Revision::Buffer(source_content_fingerprint(text)))
        } else {
            fs::metadata(path)
                .ok()
                .filter(fs::Metadata::is_file)
                .and_then(|metadata| {
                    Some(Revision::Disk {
                        modified: metadata.modified().ok()?,
                        size: metadata.len(),
                    })
                })
        };
        let Some(revision) = revision else {
            self.0.remove(path);
            return false;
        };
        if let Some((cached, declarations)) = self.0.get(path)
            && cached == &revision
        {
            return declarations.contains(name);
        }
        let disk;
        let text = if let Some(text) = overlay {
            text.as_ref()
        } else {
            let Ok(text) = nia_source::read_source_text(path) else {
                return false;
            };
            disk = text;
            &disk
        };
        let declarations: HashSet<_> = if text.contains("module")
            && let Ok(parse) = nia_syntax::parse(text, None)
        {
            parse
                .tree
                .green_root()
                .child_nodes()
                .filter_map(|item| {
                    let declaration = item.child(&SyntaxKind::ModuleDecl)?;
                    Some(declaration.token(&TokenKind::Ident)?.text().to_owned())
                })
                .collect()
        } else {
            HashSet::new()
        };
        let declared = declarations.contains(name);
        self.0.insert(path.to_owned(), (revision, declarations));
        declared
    }
}

impl Projects {
    pub(crate) fn standalone_candidates<'a>(
        &mut self,
        entry: &Path,
        open: impl Iterator<Item = &'a PathBuf> + Clone,
        overlay: impl Fn(&Path) -> Option<&'a Arc<str>>,
        cancel: Option<&Cancellation>,
    ) -> Result<Vec<PathBuf>, String> {
        let mut levels = Vec::new();
        let mut child = PathBuf::from(normalized(entry));
        while let Some(directory) = child.parent() {
            let Some(name) = child.file_stem().and_then(|name| name.to_str()) else {
                break;
            };
            let siblings: BTreeSet<PathBuf> = directory
                .read_dir()
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|file| file.path())
                .chain(
                    open.clone()
                        .filter(|path| path.parent() == Some(directory))
                        .cloned(),
                )
                .filter(|path| {
                    path != &child && path.extension().is_some_and(|value| value == "nia")
                })
                .map(|path| PathBuf::from(normalized(&path)))
                .collect();
            let mut roots = Vec::new();
            for sibling in siblings {
                if let Some(cancel) = cancel {
                    cancel.check()?;
                }
                if self
                    .standalone_headers
                    .declares(&sibling, name, overlay(&sibling))
                {
                    roots.push(sibling);
                }
            }
            levels.push(roots);
            // A tree root's modules live beside it. A non-root module's children
            // live in a directory named after that module.
            let Some(owner) = directory.file_name().and_then(|name| name.to_str()) else {
                break;
            };
            let parent = directory.with_file_name(format!("{owner}.nia"));
            if !self
                .standalone_headers
                .declares(&parent, name, overlay(&parent))
            {
                break;
            }
            child = parent;
        }
        Ok(levels.into_iter().rev().flatten().collect())
    }
}
