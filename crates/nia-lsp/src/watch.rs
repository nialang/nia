// SPDX-License-Identifier: GPL-3.0-or-later
//! Observes resolved disk inputs for clients without file watchers.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use nia_source::SourceDatabase;

const INTERVAL: Duration = Duration::from_secs(1);

type Inputs = Vec<Arc<BTreeSet<String>>>;

struct Subscription {
    document: PathBuf,
    inputs: Inputs,
    sources: Option<SourceDatabase>,
}

pub(crate) struct Watcher {
    inputs: Sender<Subscription>,
    changes: Receiver<BTreeSet<PathBuf>>,
    worker: JoinHandle<()>,
}

impl Watcher {
    pub(crate) fn start() -> std::io::Result<Self> {
        let (input_tx, input_rx) = unbounded();
        let (change_tx, change_rx) = unbounded();
        let worker = thread::Builder::new()
            .name("nia-disk-watch".into())
            .spawn(move || watch(input_rx, change_tx))?;
        Ok(Self {
            inputs: input_tx,
            changes: change_rx,
            worker,
        })
    }

    pub(crate) fn changes(&self) -> &Receiver<BTreeSet<PathBuf>> {
        &self.changes
    }

    pub(crate) fn update(&self, document: &Path, inputs: Inputs, sources: Option<SourceDatabase>) {
        let _ = self.inputs.send(Subscription {
            document: document.to_owned(),
            inputs,
            sources,
        });
    }

    pub(crate) fn stop(self) {
        drop(self.inputs);
        let _ = self.worker.join();
    }
}

fn watch(inputs: Receiver<Subscription>, changes: Sender<BTreeSet<PathBuf>>) {
    let mut documents = BTreeMap::new();
    let mut observed = BTreeMap::new();
    let mut deadline = Instant::now() + INTERVAL;
    loop {
        let update = if documents.is_empty() {
            inputs.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            inputs.recv_deadline(deadline)
        };
        match update {
            Ok(Subscription {
                document,
                inputs: paths,
                sources,
            }) => {
                if documents.is_empty() {
                    deadline = Instant::now() + INTERVAL;
                }
                let unchanged = documents.get(&document).is_some_and(|old: &Inputs| {
                    old.len() == paths.len()
                        && old
                            .iter()
                            .zip(&paths)
                            .all(|(left, right)| Arc::ptr_eq(left, right))
                });
                if !unchanged {
                    if paths.is_empty() {
                        documents.remove(&document);
                    } else {
                        documents.insert(document, paths);
                    }
                    let paths = documents
                        .values()
                        .flatten()
                        .flat_map(|graph| graph.iter())
                        .map(Path::new)
                        .collect::<BTreeSet<_>>();
                    observed.retain(|path: &PathBuf, _| paths.contains(path.as_path()));
                    let new: Vec<_> = paths
                        .into_iter()
                        .filter(|path| !observed.contains_key(*path))
                        .collect();
                    let mut loaded = BTreeMap::new();
                    if !new.is_empty()
                        && let Some(sources) = &sources
                    {
                        loaded.extend(
                            sources
                                .source_files()
                                .into_iter()
                                .map(|file| (file.path.as_str().to_owned(), file.text)),
                        );
                    }
                    let mut changed = BTreeSet::new();
                    for path in new {
                        let initial = stamp(path);
                        if sources.is_some()
                            && loaded.get(path.to_string_lossy().as_ref()).map_or(
                                initial.is_some(),
                                |loaded| {
                                    !nia_source::read_source_text(path)
                                        .is_ok_and(|disk| disk == **loaded)
                                },
                            )
                        {
                            changed.insert(path.to_owned());
                        }
                        observed.insert(path.to_owned(), initial);
                    }
                    if !changed.is_empty() && changes.send(changed).is_err() {
                        break;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if !documents.is_empty() && Instant::now() >= deadline {
            let mut changed = BTreeSet::new();
            for (path, previous) in &mut observed {
                let current = stamp(path);
                if current != *previous {
                    *previous = current;
                    changed.insert(path.clone());
                }
            }
            if !changed.is_empty() && changes.send(changed).is_err() {
                break;
            }
            deadline = Instant::now() + INTERVAL;
        }
    }
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let metadata = fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
    Some((metadata.modified().ok()?, metadata.len()))
}
