use super::*;

#[test]
fn changed_selector_skips_validation_of_the_previous_branch() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    struct SelectParity;

    impl QueryKey<RedGreenContext> for SelectParity {
        type Value = usize;
        const FINGERPRINT: QueryFingerprintPolicy = QueryFingerprintPolicy::SemanticValue;

        fn name() -> &'static str {
            "select_parity"
        }

        fn execute_result(&self, db: &QueryDb<RedGreenContext>) -> QueryResult<usize> {
            if *db.get(RedGreenInput)? == 7 {
                Ok(*db.get(StableParity)?)
            } else {
                Ok(0)
            }
        }

        fn values_equal(&self, old: &usize, new: &usize) -> bool {
            old == new
        }
    }

    let db = QueryDb::new_for_test(RedGreenContext {
        input: AtomicUsize::new(7),
        derived_executions: AtomicUsize::new(0),
        parent_executions: AtomicUsize::new(0),
    });
    // The branch gets an older node id than the input that selects it.
    assert_eq!(*db.expect_get(StableParity), 1);
    assert_eq!(*db.expect_get(SelectParity), 1);
    db.context().input.store(8, Ordering::SeqCst);
    db.validate_input(RedGreenInput, &8).unwrap();
    assert_eq!(*db.expect_get(SelectParity), 0);
    assert_eq!(db.context().derived_executions.load(Ordering::SeqCst), 1);
}

#[test]
fn consecutive_input_revisions_validate_against_latest_value() {
    let db = QueryDb::new_for_test(RedGreenContext {
        input: AtomicUsize::new(7),
        derived_executions: AtomicUsize::new(0),
        parent_executions: AtomicUsize::new(0),
    });
    let first = db.expect_get(StableParityParent);
    for value in [9, 11] {
        db.context().input.store(value, Ordering::SeqCst);
        db.validate_input(RedGreenInput, &value)
            .expect("validate red-green input");
    }
    let latest = db.expect_get(StableParityParent);
    assert!(Arc::ptr_eq(&first, &latest));
    assert_eq!(db.context().derived_executions.load(Ordering::SeqCst), 2);
    assert_eq!(db.context().parent_executions.load(Ordering::SeqCst), 1);
}

#[test]
fn stable_get_many_records_dependency_fingerprints_for_green_validation() {
    let db = QueryDb::new_for_test(RedGreenContext {
        input: AtomicUsize::new(7),
        derived_executions: AtomicUsize::new(0),
        parent_executions: AtomicUsize::new(0),
    });
    let first = db.expect_get(StableModuloBatchParent);
    assert_eq!(*first, 2);
    db.context().input.store(13, Ordering::SeqCst);
    db.validate_input(RedGreenInput, &13)
        .expect("validate red-green input");
    let latest = db.expect_get(StableModuloBatchParent);
    assert!(Arc::ptr_eq(&first, &latest));
    assert_eq!(db.context().derived_executions.load(Ordering::SeqCst), 4);
    assert_eq!(db.context().parent_executions.load(Ordering::SeqCst), 1);
    assert_eq!(
        db.query_trace()
            .expect("query trace")
            .dependencies
            .iter()
            .filter(|edge| edge.from.name == "stable_modulo_batch_parent"
                && edge.to.name == "stable_modulo")
            .count(),
        2
    );
}

#[test]
fn invalidation_during_validation_cannot_restore_stale_green_value() {
    let control = Arc::new((Mutex::new(ValidationRaceState::default()), Condvar::new()));
    let db = QueryDb::new_for_test(ValidationRaceContext {
        input: AtomicUsize::new(7),
        input_executions: AtomicUsize::new(0),
        derived_executions: AtomicUsize::new(0),
        control: Arc::clone(&control),
    });
    let first = db.expect_get(ValidationRaceDerived);
    db.context().input.store(9, Ordering::SeqCst);
    db.validate_input(ValidationRaceInput, &9)
        .expect("validate race input");
    let worker_db = db.clone();
    let latest = std::thread::scope(|scope| {
        let handle = scope.spawn(move || worker_db.expect_get(ValidationRaceDerived));
        let (lock, ready) = &*control;
        let mut state = lock.lock();
        while !state.started {
            ready.wait(&mut state);
        }
        drop(state);
        db.context().input.store(11, Ordering::SeqCst);
        db.validate_input(ValidationRaceInput, &11)
            .expect("validate race input");
        let mut state = lock.lock();
        state.release = true;
        ready.notify_all();
        drop(state);
        handle.join().expect("validation worker panicked")
    });
    assert_eq!(*latest, 1);
    assert!(!Arc::ptr_eq(&first, &latest));
    assert_eq!(db.context().input_executions.load(Ordering::SeqCst), 3);
    assert_eq!(db.context().derived_executions.load(Ordering::SeqCst), 2);
    let trace = db.query_trace().expect("query trace");
    let derived = trace
        .queries
        .iter()
        .find(|query| query.frame.name == "validation_race_derived")
        .expect("validation race derived trace");
    assert_eq!(derived.stats.validations, 1);
    assert_eq!(derived.stats.green_validations, 0);
}

#[test]
fn waiting_readers_preserve_equal_value_fingerprint_after_red_validation() {
    let control = Arc::new((Mutex::new(ValidationRaceState::default()), Condvar::new()));
    let db = QueryDb::new_for_test(ValidationRaceContext {
        input: AtomicUsize::new(7),
        input_executions: AtomicUsize::new(0),
        derived_executions: AtomicUsize::new(0),
        control: Arc::clone(&control),
    });
    let first = db.expect_get(ValidationRaceDerived);
    let slot = db.slot_for(&ValidationRaceDerived).unwrap();
    let fingerprint = slot.fingerprint().expect("initial fingerprint");
    db.context().input.store(9, Ordering::SeqCst);
    db.validate_input(ValidationRaceInput, &9).unwrap();

    std::thread::scope(|scope| {
        let owner = scope.spawn(|| db.expect_get(ValidationRaceDerived));
        let (lock, ready) = &*control;
        let mut state = lock.lock();
        while !state.started {
            ready.wait(&mut state);
        }
        drop(state);

        const READERS: usize = 8;
        let readers = (0..READERS)
            .map(|_| scope.spawn(|| db.expect_get(ValidationRaceDerived)))
            .collect::<Vec<_>>();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while slot.stats().waits < READERS && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        lock.lock().release = true;
        ready.notify_all();

        let current = owner.join().unwrap();
        for reader in readers {
            assert!(Arc::ptr_eq(&reader.join().unwrap(), &current));
        }
        assert_eq!(*current, *first);
        assert!(slot.stats().waits >= READERS);
    });
    assert_eq!(slot.fingerprint(), Some(fingerprint));
    assert_eq!(db.context().derived_executions.load(Ordering::SeqCst), 2);
}
