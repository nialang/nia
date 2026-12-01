use crate::LoaderContext;
use nia_loader_contract::{
    ProviderDemand, ProviderDemandSetId, ProviderFactRevision, ProviderFactSnapshot,
};
use nia_query::{QueryDb, QueryError, QueryFingerprintPolicy, QueryKey, QueryResult};
use parking_lot::Mutex;
use std::{collections::HashSet, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderFacts {
    revision: ProviderFactRevision,
    reset_revision: ProviderFactRevision,
    demands: HashSet<ProviderDemand>,
}

impl ProviderFacts {
    pub(crate) fn revision(&self) -> ProviderFactRevision {
        self.revision
    }

    pub(crate) fn as_snapshot(&self) -> nia_ice::IceResult<ProviderFactSnapshot> {
        ProviderFactSnapshot::new(
            self.revision,
            self.reset_revision,
            self.demands.iter().cloned(),
        )
    }

    #[cfg(test)]
    pub(crate) fn demands(&self) -> impl Iterator<Item = &ProviderDemand> {
        self.demands.iter()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderFactEvent {
    Current {
        demands: HashSet<ProviderDemand>,
    },
    Added {
        previous: ProviderFactRevision,
        demands: HashSet<ProviderDemand>,
    },
    Replaced {
        demands: HashSet<ProviderDemand>,
    },
}

#[derive(Debug)]
struct ProviderFactState {
    current: ProviderFacts,
    transition: Option<ProviderFactEvent>,
    sets: std::collections::HashMap<
        ProviderDemandSetId,
        std::collections::HashMap<nia_source::SourceIdentity, HashSet<ProviderDemand>>,
    >,
}

#[derive(Clone)]
pub(crate) struct ProviderFactStore {
    state: Arc<Mutex<ProviderFactState>>,
}

#[cfg(test)]
impl Default for ProviderFactStore {
    fn default() -> Self {
        let revision = ProviderFactRevision::new_store().expect("provider fact test store");
        Self::from_revision(revision)
    }
}

impl ProviderFactStore {
    pub(crate) fn new() -> QueryResult<Self> {
        let revision = ProviderFactRevision::new_store()
            .ok_or_else(|| QueryError::internal("provider fact owner space exhausted"))?;
        Ok(Self::from_revision(revision))
    }

    fn from_revision(revision: ProviderFactRevision) -> Self {
        Self {
            state: Arc::new(Mutex::new(ProviderFactState {
                current: ProviderFacts {
                    revision,
                    reset_revision: revision,
                    demands: HashSet::new(),
                },
                transition: None,
                sets: Default::default(),
            })),
        }
    }
}

impl ProviderFactStore {
    pub(crate) fn revision_if_nonempty(&self) -> Option<ProviderFactRevision> {
        let state = self.state.lock();
        (!state.current.demands.is_empty()).then_some(state.current.revision)
    }

    #[cfg(test)]
    pub(crate) fn contains_all(&self, demands: &[ProviderDemand]) -> bool {
        let state = self.state.lock();
        demands
            .iter()
            .all(|demand| state.current.demands.contains(demand))
    }

    pub(crate) fn update_set(
        &self,
        set: ProviderDemandSetId,
        demands: impl IntoIterator<Item = ProviderDemand>,
        extend: bool,
    ) -> QueryResult<ProviderGraphDelta> {
        let mut state = self.state.lock();
        let mut replacement = if extend {
            state.sets.get(&set).cloned().unwrap_or_default()
        } else {
            std::collections::HashMap::new()
        };
        for demand in demands {
            replacement
                .entry(demand.source_path.identity())
                .or_default()
                .insert(demand);
        }
        if state.sets.get(&set) == Some(&replacement) {
            return Ok(ProviderGraphDelta::default());
        }
        let previous_demands = state.current.demands.clone();
        let current_demands = all_demands_replacing_set(&state.sets, set, &replacement);
        let added = current_demands
            .difference(&previous_demands)
            .cloned()
            .collect::<HashSet<_>>();
        let removed = previous_demands
            .difference(&current_demands)
            .cloned()
            .collect::<HashSet<_>>();
        if added.is_empty() && removed.is_empty() {
            install_set(&mut state.sets, set, replacement);
            return Ok(ProviderGraphDelta::default());
        }
        let previous = state.current.revision;
        let revision = previous
            .next()
            .ok_or_else(|| QueryError::internal("provider fact revision overflow"))?;
        install_set(&mut state.sets, set, replacement);
        state.current.demands = current_demands;
        state.current.revision = revision;
        state.transition = Some(if removed.is_empty() {
            ProviderFactEvent::Added {
                previous,
                demands: added.clone(),
            }
        } else {
            ProviderFactEvent::Replaced {
                demands: state.current.demands.clone(),
            }
        });
        Ok(ProviderGraphDelta { added, removed })
    }

    pub(crate) fn remove_owner(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> QueryResult<ProviderGraphDelta> {
        let mut state = self.state.lock();
        if !state.sets.keys().any(|set| set.owner() == owner) {
            return Ok(ProviderGraphDelta::default());
        }
        let previous_demands = state.current.demands.clone();
        let current_demands = all_demands_without_owner(&state.sets, owner);
        let removed = previous_demands
            .difference(&current_demands)
            .cloned()
            .collect::<HashSet<_>>();
        if removed.is_empty() {
            state.sets.retain(|set, _| set.owner() != owner);
            return Ok(ProviderGraphDelta::default());
        }
        let revision = state
            .current
            .revision
            .next()
            .ok_or_else(|| QueryError::internal("provider fact revision overflow"))?;
        state.sets.retain(|set, _| set.owner() != owner);
        state.current.demands = current_demands;
        state.current.revision = revision;
        if state.current.demands.is_empty() {
            state.current.reset_revision = revision;
            state.sets.clear();
            state.transition = None;
            return Ok(ProviderGraphDelta {
                added: HashSet::new(),
                removed,
            });
        }
        state.transition = Some(ProviderFactEvent::Replaced {
            demands: state.current.demands.clone(),
        });
        Ok(ProviderGraphDelta {
            added: HashSet::new(),
            removed,
        })
    }

    pub(crate) fn remove_source(
        &self,
        source: &nia_source::SourcePath,
    ) -> QueryResult<ProviderGraphDelta> {
        let mut state = self.state.lock();
        if !state
            .sets
            .values()
            .any(|sources| sources.contains_key(&source.identity()))
        {
            return Ok(ProviderGraphDelta::default());
        }
        let previous_demands = state.current.demands.clone();
        let current_demands = all_demands_without_source(&state.sets, &source.identity());
        let removed = previous_demands
            .difference(&current_demands)
            .cloned()
            .collect::<HashSet<_>>();
        if removed.is_empty() {
            for sources in state.sets.values_mut() {
                sources.remove(&source.identity());
            }
            state.sets.retain(|_, sources| !sources.is_empty());
            return Ok(ProviderGraphDelta::default());
        }
        let revision = state
            .current
            .revision
            .next()
            .ok_or_else(|| QueryError::internal("provider fact revision overflow"))?;
        for sources in state.sets.values_mut() {
            sources.remove(&source.identity());
        }
        state.sets.retain(|_, sources| !sources.is_empty());
        state.current.demands = current_demands;
        state.current.revision = revision;
        if state.current.demands.is_empty() {
            state.current.reset_revision = revision;
            state.sets.clear();
            state.transition = None;
        } else {
            state.transition = Some(ProviderFactEvent::Replaced {
                demands: state.current.demands.clone(),
            });
        }
        Ok(ProviderGraphDelta {
            added: HashSet::new(),
            removed,
        })
    }

    pub(crate) fn demands_for_owner(
        &self,
        owner: nia_loader_contract::ProviderDemandOwner,
    ) -> HashSet<ProviderDemand> {
        self.state
            .lock()
            .sets
            .iter()
            .filter(|(set, _)| set.owner() == owner)
            .flat_map(|(_, sources)| sources.values().flat_map(|demands| demands.iter().cloned()))
            .collect()
    }

    /// Changes ownership without altering the union or its revision.
    pub(crate) fn transfer_set(&self, from: ProviderDemandSetId, to: ProviderDemandSetId) {
        if from == to {
            return;
        }
        let mut state = self.state.lock();
        if let Some(sources) = state.sets.remove(&from) {
            let target = state.sets.entry(to).or_default();
            for (source, demands) in sources {
                target.entry(source).or_default().extend(demands);
            }
        }
    }

    pub(crate) fn clear(&self) -> QueryResult<Option<ProviderFactRevision>> {
        let mut state = self.state.lock();
        if state.current.demands.is_empty() {
            state.sets.clear();
            Ok(None)
        } else {
            let previous = state.current.revision;
            let revision = previous
                .next()
                .ok_or_else(|| QueryError::internal("provider fact revision overflow"))?;
            state.current.demands.clear();
            state.sets.clear();
            state.current.revision = revision;
            state.current.reset_revision = revision;
            state.transition = None;
            Ok(Some(previous))
        }
    }

    pub(crate) fn event(&self, revision: ProviderFactRevision) -> Option<ProviderFactEvent> {
        let state = self.state.lock();
        (state.current.revision == revision).then(|| {
            state
                .transition
                .clone()
                .unwrap_or_else(|| ProviderFactEvent::Current {
                    demands: state.current.demands.clone(),
                })
        })
    }

    pub(crate) fn compact_transition(&self, revision: ProviderFactRevision) {
        let mut state = self.state.lock();
        if state.current.revision == revision {
            state.transition = None;
        }
    }

    fn snapshot(&self) -> ProviderFacts {
        self.state.lock().current.clone()
    }

    #[cfg(test)]
    pub(crate) fn retained_transition_count(&self) -> usize {
        usize::from(self.state.lock().transition.is_some())
    }
}

fn all_demands_replacing_set(
    sets: &std::collections::HashMap<
        ProviderDemandSetId,
        std::collections::HashMap<nia_source::SourceIdentity, HashSet<ProviderDemand>>,
    >,
    replaced_set: ProviderDemandSetId,
    replacement: &std::collections::HashMap<nia_source::SourceIdentity, HashSet<ProviderDemand>>,
) -> HashSet<ProviderDemand> {
    let mut demands = sets
        .iter()
        .filter(|(set, _)| **set != replaced_set)
        .flat_map(|(_, sources)| sources.values())
        .flat_map(|demands| demands.iter().cloned())
        .collect::<HashSet<_>>();
    demands.extend(
        replacement
            .values()
            .flat_map(|demands| demands.iter().cloned()),
    );
    demands
}

fn all_demands_without_owner(
    sets: &std::collections::HashMap<
        ProviderDemandSetId,
        std::collections::HashMap<nia_source::SourceIdentity, HashSet<ProviderDemand>>,
    >,
    removed_owner: nia_loader_contract::ProviderDemandOwner,
) -> HashSet<ProviderDemand> {
    sets.iter()
        .filter(|(set, _)| set.owner() != removed_owner)
        .flat_map(|(_, sources)| sources.values())
        .flat_map(|demands| demands.iter().cloned())
        .collect()
}

fn all_demands_without_source(
    sets: &std::collections::HashMap<
        ProviderDemandSetId,
        std::collections::HashMap<nia_source::SourceIdentity, HashSet<ProviderDemand>>,
    >,
    removed_source: &nia_source::SourceIdentity,
) -> HashSet<ProviderDemand> {
    sets.values()
        .flat_map(|sources| {
            sources
                .iter()
                .filter(|(source, _)| *source != removed_source)
                .map(|(_, demands)| demands)
        })
        .flat_map(|demands| demands.iter().cloned())
        .collect()
}

fn install_set(
    sets: &mut std::collections::HashMap<
        ProviderDemandSetId,
        std::collections::HashMap<nia_source::SourceIdentity, HashSet<ProviderDemand>>,
    >,
    set: ProviderDemandSetId,
    replacement: std::collections::HashMap<nia_source::SourceIdentity, HashSet<ProviderDemand>>,
) {
    if replacement.is_empty() {
        sets.remove(&set);
    } else {
        sets.insert(set, replacement);
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct ProviderGraphDelta {
    pub(crate) added: HashSet<ProviderDemand>,
    pub(crate) removed: HashSet<ProviderDemand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ProviderDemandsQuery;

impl QueryKey<LoaderContext> for ProviderDemandsQuery {
    type Value = ProviderFacts;

    const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

    fn name() -> &'static str {
        "provider_demands"
    }

    fn execute_result(&self, db: &QueryDb<LoaderContext>) -> QueryResult<Self::Value> {
        Ok(db.context().provider_facts.snapshot())
    }

    fn values_equal(&self, old: &Self::Value, new: &Self::Value) -> bool {
        old == new
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_loader_contract::ProviderRequest;
    use nia_source::SourcePath;
    use nia_symbol::SymbolId;

    fn test_set() -> ProviderDemandSetId {
        ProviderDemandSetId::new(
            nia_loader_contract::ProviderDemandOwner::new().expect("test owner"),
            nia_loader_contract::ProviderDemandSetKind::Interactive,
        )
    }

    #[test]
    fn provider_fact_store_retains_only_the_current_transition() {
        assert_eq!(std::mem::size_of::<ProviderFactRevision>(), 16);
        let store = ProviderFactStore::default();
        let set = test_set();
        let demand = ProviderDemand {
            source_path: SourcePath::new("main.nia"),
            request: ProviderRequest::Method {
                target_type_name: None,
                target_package: nia_symbol::known::STD,
                target_module_segments: Vec::new(),
                method_name: Some(SymbolId::default()),
            },
        };
        let initial = store.snapshot();
        assert!(initial.demands().next().is_none());
        assert_ne!(
            initial.revision(),
            ProviderFactStore::default().snapshot().revision()
        );

        assert_eq!(
            store
                .update_set(set, [demand.clone()], false)
                .expect("insert test demand")
                .added
                .len(),
            1
        );
        let added = store.snapshot();
        assert!(added.revision() > initial.revision());
        assert!(store.event(initial.revision()).is_none());
        assert_eq!(store.retained_transition_count(), 1);
        assert!(
            store
                .update_set(set, [demand], true)
                .expect("repeat test demand")
                .added
                .is_empty()
        );
        assert_eq!(store.snapshot().revision(), added.revision());

        store.compact_transition(added.revision());
        assert_eq!(store.retained_transition_count(), 0);
        assert_eq!(
            store.event(added.revision()),
            Some(ProviderFactEvent::Current {
                demands: added.demands.clone()
            })
        );

        assert_eq!(
            store.clear().expect("clear test provider facts"),
            Some(added.revision())
        );
        let cleared = store.snapshot();
        assert!(cleared.revision() > added.revision());
        assert!(cleared.demands().next().is_none());
        assert_eq!(
            store.event(cleared.revision()),
            Some(ProviderFactEvent::Current {
                demands: HashSet::new()
            })
        );

        let replacement = ProviderDemand {
            source_path: SourcePath::new("main.nia"),
            request: ProviderRequest::TraitImpl {
                target_type_name: None,
                target_package: None,
                target_module_segments: Vec::new(),
                trait_name: SymbolId::default(),
                trait_package: None,
                trait_type_arguments: Vec::new(),
            },
        };
        assert_eq!(
            store
                .update_set(set, [replacement.clone()], false)
                .expect("insert replacement demand"),
            ProviderGraphDelta {
                added: HashSet::from([replacement]),
                removed: HashSet::new(),
            }
        );
        let replaced = store.snapshot();
        assert!(store.event(cleared.revision()).is_none());
        assert_eq!(
            store.event(replaced.revision()),
            Some(ProviderFactEvent::Added {
                previous: cleared.revision(),
                demands: HashSet::from([ProviderDemand {
                    source_path: SourcePath::new("main.nia"),
                    request: ProviderRequest::TraitImpl {
                        target_type_name: None,
                        target_package: None,
                        target_module_segments: Vec::new(),
                        trait_name: SymbolId::default(),
                        trait_package: None,
                        trait_type_arguments: Vec::new(),
                    },
                }])
            })
        );
    }

    #[test]
    fn provider_sets_form_a_union_and_replacement_preserves_shared_demands() {
        let store = ProviderFactStore::default();
        let first = test_set();
        let second = test_set();
        let demand = ProviderDemand {
            source_path: SourcePath::new("shared.nia"),
            request: ProviderRequest::Method {
                target_type_name: None,
                target_package: nia_symbol::known::STD,
                target_module_segments: Vec::new(),
                method_name: Some(SymbolId::default()),
            },
        };

        assert_eq!(
            store.update_set(first, [demand.clone()], false).unwrap(),
            ProviderGraphDelta {
                added: HashSet::from([demand.clone()]),
                removed: HashSet::new(),
            }
        );
        assert_eq!(
            store.update_set(second, [demand.clone()], false).unwrap(),
            ProviderGraphDelta::default()
        );
        assert_eq!(
            store.update_set(first, [], false).unwrap(),
            ProviderGraphDelta::default()
        );
        assert!(store.snapshot().demands.contains(&demand));
        assert_eq!(
            store.update_set(second, [], false).unwrap(),
            ProviderGraphDelta {
                added: HashSet::new(),
                removed: HashSet::from([demand]),
            }
        );
        assert!(store.snapshot().demands.is_empty());
    }

    #[test]
    fn replacing_one_source_bucket_preserves_other_sources_in_the_same_set() {
        let store = ProviderFactStore::default();
        let set = test_set();
        let demand = |path: &str, name| ProviderDemand {
            source_path: SourcePath::new(path),
            request: ProviderRequest::Method {
                target_type_name: None,
                target_package: nia_symbol::known::STD,
                target_module_segments: Vec::new(),
                method_name: Some(name),
            },
        };
        let main = demand("main.nia", SymbolId::default());
        let child = demand("child.nia", SymbolId::default());
        store
            .update_set(set, [main.clone(), child.clone()], false)
            .expect("install both module buckets");
        let removed = store
            .remove_source(&SourcePath::new("main.nia"))
            .expect("remove edited source bucket");

        assert_eq!(removed.removed, HashSet::from([main]));
        assert_eq!(store.demands_for_owner(set.owner()), HashSet::from([child]));
    }
}
