// SPDX-License-Identifier: GPL-3.0-or-later
//! Concurrent text storage for Nia's stable content-addressed symbols.
//!
//! [`SymbolId`] is derived from the stable hash of its text, so independently
//! created tables agree on identity. A table retains the reverse mapping used
//! by diagnostics and persistence decoding, and rejects the otherwise-unsound
//! case where distinct strings produce the same ID. Both [`SymbolTable::new`]
//! and [`Default`] install every [`known`] symbol.

use std::{
    collections::{HashMap, hash_map::Entry},
    fmt,
    sync::Arc,
};

use parking_lot::RwLock;

pub use nia_symbol::{
    SymbolId, SymbolMap, SymbolSet, SymbolText, known, stable_hash, unresolved_symbol_text,
};

#[derive(Debug, Clone, PartialEq, Eq)]
/// Details of a stable symbol hash collision.
pub struct SymbolCollision {
    /// Hash identity shared by the colliding texts.
    pub symbol: SymbolId,
    /// Text already registered for the identity.
    pub existing: Arc<str>,
    /// Text rejected because it has the same identity.
    pub incoming: Arc<str>,
}

impl fmt::Display for SymbolCollision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "symbol collision for {:#018x}: `{}` and `{}`",
            self.symbol.raw(),
            self.existing,
            self.incoming
        )
    }
}

impl std::error::Error for SymbolCollision {}

#[derive(Debug, Clone)]
/// A shareable symbol text registry for one compiler session.
///
/// Clones share the same registry. Equality intentionally tests that shared
/// ownership, rather than comparing accumulated text, because symbol tables
/// are mutable session services rather than immutable semantic products.
pub struct SymbolTable {
    inner: Arc<RwLock<SymbolTableInner>>,
}

#[derive(Debug, Default)]
struct SymbolTableInner {
    by_id: HashMap<SymbolId, Arc<str>>,
}

impl SymbolTable {
    /// Creates a table pre-populated with all well-known compiler symbols.
    pub fn new() -> Self {
        let table = Self {
            inner: Arc::new(RwLock::new(SymbolTableInner::default())),
        };
        table.install_known_symbols();
        table
    }

    /// Interns text by stable hash, reporting collisions instead of overwriting.
    pub fn intern(&self, text: &str) -> Result<SymbolId, SymbolCollision> {
        let symbol = SymbolId::from_stable_hash(stable_hash(text));
        if let Some(existing) = self.inner.read().by_id.get(&symbol) {
            return if existing.as_ref() == text {
                Ok(symbol)
            } else {
                Err(SymbolCollision {
                    symbol,
                    existing: existing.clone(),
                    incoming: Arc::<str>::from(text),
                })
            };
        }
        let incoming = Arc::<str>::from(text);
        let mut inner = self.inner.write();
        match inner.by_id.entry(symbol) {
            Entry::Occupied(entry) if entry.get().as_ref() != text => Err(SymbolCollision {
                symbol,
                existing: entry.get().clone(),
                incoming,
            }),
            Entry::Occupied(_) => Ok(symbol),
            Entry::Vacant(entry) => {
                entry.insert(incoming);
                Ok(symbol)
            }
        }
    }

    /// Adds every registered symbol from another table to this registry.
    ///
    /// Both tables use stable content identities, so combining independently
    /// populated registries preserves existing symbol IDs. A hash collision
    /// is reported before any conflicting entry can replace existing text.
    pub fn merge_from(&self, other: &Self) -> Result<(), SymbolCollision> {
        if self == other {
            return Ok(());
        }
        let symbols = other
            .inner
            .read()
            .by_id
            .iter()
            .map(|(symbol, text)| (*symbol, Arc::clone(text)))
            .collect::<Vec<_>>();
        for (symbol, text) in symbols {
            if self.intern(&text)? != symbol {
                return Err(SymbolCollision {
                    symbol,
                    existing: self.resolve(symbol).unwrap_or_default(),
                    incoming: text,
                });
            }
        }
        Ok(())
    }

    /// Resolves a symbol to its registered text, if present.
    pub fn resolve(&self, symbol: SymbolId) -> Option<Arc<str>> {
        self.inner.read().by_id.get(&symbol).cloned()
    }

    /// Creates a clonable resolver view backed by this table.
    pub fn resolver(&self) -> SymbolResolver {
        SymbolResolver {
            table: self.clone(),
        }
    }

    fn install_known_symbols(&self) {
        let mut inner = self.inner.write();
        for (symbol, text) in known::WELL_KNOWN {
            inner
                .by_id
                .entry(*symbol)
                .or_insert_with(|| Arc::<str>::from(*text));
        }
    }
}

impl Default for SymbolTable {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for SymbolTable {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for SymbolTable {}

impl SymbolText for SymbolTable {
    fn symbol_text(&self, symbol: SymbolId) -> Option<Arc<str>> {
        self.resolve(symbol)
    }
}

#[derive(Debug, Clone)]
/// Read-only symbol text resolver backed by a shared [`SymbolTable`].
pub struct SymbolResolver {
    table: SymbolTable,
}

impl SymbolResolver {
    /// Resolves a symbol through the shared table.
    pub fn resolve(&self, symbol: SymbolId) -> Option<Arc<str>> {
        self.table.resolve(symbol)
    }

    /// Creates a display adapter with unresolved-symbol fallback formatting.
    pub fn display(&self, symbol: SymbolId) -> ResolvedSymbolDisplay<'_> {
        ResolvedSymbolDisplay {
            resolver: self,
            symbol,
        }
    }
}

/// Deferred display wrapper for a resolved or unresolved symbol.
pub struct ResolvedSymbolDisplay<'a> {
    resolver: &'a SymbolResolver,
    symbol: SymbolId,
}

impl fmt::Display for ResolvedSymbolDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.resolver.resolve(self.symbol) {
            Some(text) => f.write_str(&text),
            None => f.write_str(&unresolved_symbol_text(self.symbol)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_returns_stable_content_id() {
        let table = SymbolTable::new();
        let first = table.intern("value").unwrap();
        let second = table.intern("value").unwrap();

        assert_eq!(first, second);
        assert_eq!(first, SymbolId::from_stable_hash(stable_hash("value")));
    }

    #[test]
    fn known_symbols_are_resolvable_without_interning() {
        let table = SymbolTable::new();

        assert_eq!(table.resolve(known::std()).as_deref(), Some("std"));
    }

    #[test]
    fn default_installs_the_same_well_known_symbol_registry() {
        let table = SymbolTable::default();
        let mut by_id = HashMap::new();

        for &(symbol, text) in known::WELL_KNOWN {
            assert_eq!(symbol, SymbolId::from_stable_hash(stable_hash(text)));
            assert_eq!(table.resolve(symbol).as_deref(), Some(text));
            assert_eq!(
                by_id.insert(symbol, text),
                None,
                "well-known symbols must not contain duplicate IDs"
            );
        }
    }

    #[test]
    fn cloned_tables_share_registration_and_resolver_display() {
        let table = SymbolTable::new();
        let clone = table.clone();
        let symbol = table.intern("session_name").expect("intern symbol");
        let resolver = clone.resolver();

        assert_eq!(table, clone);
        assert_eq!(resolver.resolve(symbol).as_deref(), Some("session_name"));
        assert_eq!(resolver.display(symbol).to_string(), "session_name");
    }

    #[test]
    fn symbol_tables_merge_registrations_without_changing_ids() {
        let first = SymbolTable::new();
        let second = SymbolTable::new();
        let first_symbol = first.intern("first_name").unwrap();
        let second_symbol = second.intern("second_name").unwrap();

        first.merge_from(&second).unwrap();

        assert_eq!(first.resolve(first_symbol).as_deref(), Some("first_name"));
        assert_eq!(first.resolve(second_symbol).as_deref(), Some("second_name"));
        assert_eq!(
            second.resolve(second_symbol).as_deref(),
            Some("second_name")
        );
    }

    #[test]
    fn concurrent_interning_converges_on_one_registration() {
        const WORKERS: usize = 8;

        let table = SymbolTable::new();
        let barrier = Arc::new(std::sync::Barrier::new(WORKERS));
        let workers = (0..WORKERS)
            .map(|_| {
                let table = table.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    table
                        .intern("concurrent_name")
                        .expect("concurrent symbol registration")
                })
            })
            .collect::<Vec<_>>();
        let expected = SymbolId::from_stable_hash(stable_hash("concurrent_name"));

        for worker in workers {
            assert_eq!(worker.join().expect("join symbol worker"), expected);
        }
        assert_eq!(table.resolve(expected).as_deref(), Some("concurrent_name"));
    }

    #[test]
    fn resolver_display_uses_deterministic_unknown_marker() {
        let resolver = SymbolTable::new().resolver();
        let unknown = SymbolId::from_stable_hash(0xabcd);

        assert_eq!(resolver.resolve(unknown), None);
        assert_eq!(
            resolver.display(unknown).to_string(),
            "<unresolved symbol 0x000000000000abcd>"
        );
    }
}
