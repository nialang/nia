// SPDX-License-Identifier: GPL-3.0-or-later
//! Completion candidates and the source snapshots used to resolve them.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use lsp_types::{CompletionItem, Documentation, MarkupContent, MarkupKind};
use nia_syntax::Parse;
use serde::Deserialize;

#[derive(Clone)]
#[cfg_attr(test, derive(Debug))]
pub(crate) struct DocumentationSource {
    parse: Arc<Parse>,
    start: usize,
}

impl DocumentationSource {
    pub(crate) fn new(parse: &Arc<Parse>, start: usize) -> Option<Self> {
        parse.tree.has_leading_documentation(start).then(|| Self {
            parse: Arc::clone(parse),
            start,
        })
    }

    fn read(&self) -> Option<String> {
        self.parse.tree.leading_documentation(self.start)
    }
}

#[derive(Clone)]
#[cfg_attr(test, derive(Debug))]
pub(crate) struct Candidate {
    pub(crate) item: CompletionItem,
    pub(crate) docs: Option<DocumentationSource>,
}

impl From<CompletionItem> for Candidate {
    fn from(item: CompletionItem) -> Self {
        Self { item, docs: None }
    }
}

impl std::ops::Deref for Candidate {
    type Target = CompletionItem;

    fn deref(&self) -> &CompletionItem {
        &self.item
    }
}

impl std::ops::DerefMut for Candidate {
    fn deref_mut(&mut self) -> &mut CompletionItem {
        &mut self.item
    }
}

#[cfg(test)]
impl Candidate {
    pub(crate) fn documentation(&self) -> Option<Documentation> {
        self.docs.as_ref()?.read().map(Documentation::String)
    }
}

#[cfg(test)]
impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.item == other.item && self.documentation() == other.documentation()
    }
}

const RETAINED_LISTS: usize = 8;

#[derive(Default)]
pub(crate) struct Presentation {
    deferred: bool,
    markdown: bool,
    retained: Mutex<RetainedLists>,
}

#[derive(Default)]
struct RetainedLists {
    first: u64,
    lists: VecDeque<HashMap<usize, DocumentationSource>>,
}

#[derive(serde::Serialize, Deserialize)]
struct DocumentationHandle {
    list: u64,
    index: usize,
}

impl Presentation {
    pub(crate) fn for_client(client: Option<lsp_types::CompletionItemCapability>) -> Self {
        let client = client.unwrap_or_default();
        Self {
            deferred: client.resolve_support.is_some_and(|support| {
                support
                    .properties
                    .iter()
                    .any(|property| property == "documentation")
            }),
            markdown: client
                .documentation_format
                .as_ref()
                .and_then(|formats| formats.first())
                == Some(&MarkupKind::Markdown),
            retained: Mutex::default(),
        }
    }

    pub(crate) fn items(&self, candidates: Vec<Candidate>) -> Vec<CompletionItem> {
        if !self.deferred {
            return candidates
                .into_iter()
                .map(|candidate| {
                    let mut item = candidate.item;
                    item.documentation = candidate
                        .docs
                        .as_ref()
                        .and_then(|docs| self.documentation(docs));
                    item
                })
                .collect();
        }
        if !candidates.iter().any(|candidate| candidate.docs.is_some()) {
            return candidates
                .into_iter()
                .map(|candidate| candidate.item)
                .collect();
        }

        let mut retained = self
            .retained
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let list = retained.first + retained.lists.len() as u64;
        if retained.lists.len() == RETAINED_LISTS {
            retained.lists.pop_front();
            retained.first += 1;
        }
        let mut sources = HashMap::new();
        let items = candidates
            .into_iter()
            .enumerate()
            .map(|(index, candidate)| {
                let mut item = candidate.item;
                if let Some(docs) = candidate.docs {
                    item.data = Some(serde_json::json!(DocumentationHandle { list, index }));
                    sources.insert(index, docs);
                }
                item
            })
            .collect();
        retained.lists.push_back(sources);
        items
    }

    pub(crate) fn resolve_documentation(&self, item: &CompletionItem) -> Option<Documentation> {
        let source = item.data.as_ref().and_then(|data| self.lookup(data))?;
        self.documentation(&source)
    }

    #[cfg(test)]
    pub(crate) fn resolve(&self, mut item: CompletionItem) -> CompletionItem {
        if let Some(documentation) = self.resolve_documentation(&item) {
            item.documentation = Some(documentation);
        }
        item
    }

    fn lookup(&self, data: &serde_json::Value) -> Option<DocumentationSource> {
        let handle = DocumentationHandle::deserialize(data).ok()?;
        let retained = self
            .retained
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let list = usize::try_from(handle.list.checked_sub(retained.first)?).ok()?;
        retained.lists.get(list)?.get(&handle.index).cloned()
    }

    fn documentation(&self, source: &DocumentationSource) -> Option<Documentation> {
        let value = source.read()?;
        Some(if self.markdown {
            Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            })
        } else {
            Documentation::String(value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{
        CompletionItemCapability, CompletionItemCapabilityResolveSupport, CompletionItemKind,
    };

    fn documented_candidate(parse: &Arc<Parse>) -> Candidate {
        Candidate {
            item: CompletionItem {
                label: "documented".into(),
                kind: Some(CompletionItemKind::FUNCTION),
                detail: Some("fun documented() ()".into()),
                ..CompletionItem::default()
            },
            docs: DocumentationSource::new(
                parse,
                parse.tree.source().find("fun documented").unwrap(),
            ),
        }
    }

    fn resolve_capability() -> CompletionItemCapability {
        CompletionItemCapability {
            documentation_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
            resolve_support: Some(CompletionItemCapabilityResolveSupport {
                properties: vec!["documentation".into()],
            }),
            ..CompletionItemCapability::default()
        }
    }

    #[test]
    fn supported_clients_resolve_markdown_documentation_on_demand() {
        let parse = Arc::new(
            nia_syntax::parse("/// **Useful** API\nfun documented() () {}", None).unwrap(),
        );
        let presentation = Presentation::for_client(Some(resolve_capability()));
        let mut items = presentation.items(vec![documented_candidate(&parse)]);
        assert_eq!(items[0].documentation, None);
        assert!(items[0].data.is_some());

        let resolved = presentation.resolve(items.pop().unwrap());
        assert_eq!(
            resolved.documentation,
            Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: "**Useful** API".into(),
            })),
        );
    }

    #[test]
    fn clients_without_documentation_resolution_keep_eager_plaintext() {
        let parse =
            Arc::new(nia_syntax::parse("/// Useful API\nfun documented() () {}", None).unwrap());
        let presentation = Presentation::for_client(Some(CompletionItemCapability {
            documentation_format: Some(vec![MarkupKind::PlainText]),
            ..CompletionItemCapability::default()
        }));
        let items = presentation.items(vec![documented_candidate(&parse)]);
        assert_eq!(
            items[0].documentation,
            Some(Documentation::String("Useful API".into())),
        );
        assert_eq!(items[0].data, None);
    }

    #[test]
    fn expired_completion_lists_do_not_resolve_stale_handles() {
        let parse =
            Arc::new(nia_syntax::parse("/// Useful API\nfun documented() () {}", None).unwrap());
        let presentation = Presentation::for_client(Some(resolve_capability()));
        let mut first = presentation
            .items(vec![documented_candidate(&parse)])
            .pop()
            .unwrap();
        for _ in 0..RETAINED_LISTS {
            presentation.items(vec![documented_candidate(&parse)]);
        }
        let stale = presentation.resolve(first.clone());
        assert_eq!(stale.documentation, None);
        assert_eq!(stale.data, first.data.take());
    }
}
