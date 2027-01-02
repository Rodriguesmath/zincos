use super::*;

#[test]
fn session_state_index_transitions_and_generation() {
    let mut session = SessionState::new("sess-1");
    assert_eq!(session.session_id, "sess-1");
    assert_eq!(session.generation, 0);
    assert_eq!(session.index_state, IndexState::Empty);
    assert_eq!(session.ledger.summary(), LedgerSummary::default());

    let gen1 = session.bump_generation();
    assert_eq!(gen1, 1);
    session.set_index_ready(PathBuf::from(".zincos/idx"));
    assert_eq!(
        session.index_state,
        IndexState::Ready {
            generation: 1,
            idx_path: PathBuf::from(".zincos/idx"),
        }
    );

    session.set_index_failed("corrupt header");
    assert_eq!(
        session.index_state,
        IndexState::Failed("corrupt header".to_string())
    );

    let gen2 = session.bump_generation();
    assert_eq!(gen2, 2);
    session.set_index_ready(".git/zincos/idx");
    assert_eq!(
        session.index_state,
        IndexState::Ready {
            generation: 2,
            idx_path: PathBuf::from(".git/zincos/idx"),
        }
    );
}

#[test]
fn session_state_per_repo_generation_isolation() {
    let mut session = SessionState::new("sess-repo-iso");
    assert_eq!(session.repo_generation("repo-a"), 0);
    assert_eq!(session.repo_generation("repo-b"), 0);

    session.bump_generation();
    assert_eq!(session.generation, 1);
    assert_eq!(session.repo_generation("repo-a"), 0);
    assert_eq!(session.repo_generation("repo-b"), 0);

    session.set_repo_generation("repo-a", 3);
    assert_eq!(session.repo_generation("repo-a"), 3);
    assert_eq!(session.repo_generation("repo-b"), 0);
    assert_eq!(session.generation, 1);

    session.set_repo_generation("repo-b", 7);
    assert_eq!(session.repo_generation("repo-a"), 3);
    assert_eq!(session.repo_generation("repo-b"), 7);
}

#[test]
fn session_state_initializes_comp_cache_and_memory() {
    let session = SessionState::new("sess-2b");
    assert_eq!(session.comp_cache.stats(), (0, 0, 0));
    let mut s = session;
    assert!(s.memory.recall("repo_x", "anything", 3, None).is_empty());
}

#[test]
fn session_record_confidence_and_ledger_has_path() {
    let mut session = SessionState::new("sess-3");
    assert_eq!(session.low_conf_streak, 0);

    session.record_confidence(true);
    assert_eq!(session.low_conf_streak, 1);
    session.record_confidence(true);
    assert_eq!(session.low_conf_streak, 2);
    session.record_confidence(false);
    assert_eq!(session.low_conf_streak, 0);

    session.low_conf_streak = u32::MAX;
    session.record_confidence(true);
    assert_eq!(session.low_conf_streak, u32::MAX);

    assert!(!session.ledger.has_path("repo-a", "src/lib.rs"));
    session.ledger.check_and_record(
        "repo-a",
        "src/lib.rs",
        Some("helper"),
        Some((1, 20)),
        Some(42),
        1,
        128,
    );
    assert!(session.ledger.has_path("repo-a", "src/lib.rs"));
    assert!(!session.ledger.has_path("repo-b", "src/lib.rs"));
    assert!(!session.ledger.has_path("repo-a", "src/main.rs"));
}

#[test]
fn session_state_index_identity_isolation_between_repos() {
    let mut session = SessionState::new("sess-identity-iso");
    assert_eq!(session.repo_identity("repo_a"), None);
    assert_eq!(session.repo_identity("repo_b"), None);
    assert_eq!(session.repo_generation("repo_a"), 0);
    assert_eq!(session.repo_generation("repo_b"), 0);

    let fp_a = fnv1a64_bytes(&[b"repo_a", b"v1"]);
    let fp_b = fnv1a64_bytes(&[b"repo_b", b"v2"]);

    session.set_repo_identity("repo_a", 4, fp_a);
    assert_eq!(session.repo_generation("repo_a"), 4);
    assert_eq!(
        session.repo_identity("repo_a"),
        Some(&IndexIdentity {
            repo_key: "repo_a".to_string(),
            generation: IndexGeneration(4),
            content_fingerprint: fp_a,
        })
    );
    assert_eq!(session.repo_identity("repo_b"), None);
    assert_eq!(session.repo_generation("repo_b"), 0);

    session.set_repo_identity("repo_b", 9, fp_b);
    assert_eq!(session.repo_generation("repo_b"), 9);
    assert_eq!(
        session.repo_identity("repo_b"),
        Some(&IndexIdentity {
            repo_key: "repo_b".to_string(),
            generation: IndexGeneration(9),
            content_fingerprint: fp_b,
        })
    );
    // Updating repo_b leaves repo_a intact.
    assert_eq!(session.repo_generation("repo_a"), 4);
    assert_eq!(
        session.repo_identity("repo_a"),
        Some(&IndexIdentity {
            repo_key: "repo_a".to_string(),
            generation: IndexGeneration(4),
            content_fingerprint: fp_a,
        })
    );

    let fp_a2 = fnv1a64_bytes(&[b"repo_a", b"v2"]);
    session.set_repo_identity("repo_a", 5, fp_a2);
    assert_eq!(session.repo_generation("repo_a"), 5);
    assert_eq!(
        session
            .repo_identity("repo_a")
            .map(|id| id.content_fingerprint),
        Some(fp_a2)
    );
    assert_eq!(session.repo_generation("repo_b"), 9);
    assert_eq!(
        session
            .repo_identity("repo_b")
            .map(|id| id.content_fingerprint),
        Some(fp_b)
    );
}

#[test]
fn session_manager_isolates_state_and_response_seq() {
    let mut mgr = SessionManager::new();
    assert_eq!(mgr.active_count(), 0);

    let s1 = mgr.open(None, 100);
    let s2 = mgr.open(Some(120), 105);
    assert_ne!(s1, s2);
    assert_eq!(mgr.active_count(), 2);

    {
        let st1 = mgr.get_mut(s1, 110).unwrap();
        assert_eq!(st1.ttl_secs, DEFAULT_SESSION_TTL_SECS);
        assert_eq!(st1.created_epoch_s, 100);
        assert_eq!(st1.last_active_epoch_s, 110);
        assert_eq!(st1.next_seq, ResponseSeq(0));
        assert_eq!(st1.advance_seq(), ResponseSeq(1));
        assert_eq!(st1.advance_seq(), ResponseSeq(2));
        st1.set_repo_generation("repo_a", 7);
        st1.ledger
            .check_and_record("repo_a", "src/a.rs", None, None, Some(1), 7, 64);
    }

    {
        let st2 = mgr.get_mut(s2, 115).unwrap();
        assert_eq!(st2.ttl_secs, 120);
        assert_eq!(st2.created_epoch_s, 105);
        assert_eq!(st2.last_active_epoch_s, 115);
        assert_eq!(st2.next_seq, ResponseSeq(0));
        assert_eq!(st2.advance_seq(), ResponseSeq(1));
        assert_eq!(st2.repo_generation("repo_a"), 0);
        assert!(!st2.ledger.has_path("repo_a", "src/a.rs"));
    }

    let st1_again = mgr.get_mut(s1, 120).unwrap();
    assert_eq!(st1_again.next_seq, ResponseSeq(2));
    assert_eq!(st1_again.repo_generation("repo_a"), 7);
}

#[test]
fn session_manager_monotonic_ids_never_reuse_closed_or_expired() {
    let mut mgr = SessionManager::new();

    let s1 = mgr.open(Some(10), 100);
    let s2 = mgr.open(Some(10), 100);
    let s3 = mgr.open(Some(10), 100);
    assert_eq!(s1, SessionId(1));
    assert_eq!(s2, SessionId(2));
    assert_eq!(s3, SessionId(3));

    // Close s2 and expire s1; subsequent opens must strictly advance past s3.
    mgr.close(s2).unwrap();
    assert_eq!(
        mgr.get_mut(s1, 111).unwrap_err(),
        SessionLookupError::Expired(1)
    );

    let s4 = mgr.open(Some(10), 111);
    let s5 = mgr.open(Some(10), 111);
    assert_eq!(s4, SessionId(4));
    assert_eq!(s5, SessionId(5));
    assert_eq!(mgr.active_count(), 3);
}

#[test]
fn session_manager_unknown_expired_and_eviction() {
    let mut mgr = SessionManager::with_limits(SessionLimits {
        max_sessions: 2,
        ..SessionLimits::default()
    });

    assert_eq!(
        mgr.get_mut(SessionId(99), 10).unwrap_err(),
        SessionLookupError::Unknown(99)
    );
    assert_eq!(
        mgr.close(SessionId(99)),
        Err(SessionLookupError::Unknown(99))
    );
    assert_eq!(
        SessionLookupError::Unknown(99).to_string(),
        "unknown session: 99"
    );
    assert_eq!(
        SessionLookupError::Expired(7).to_string(),
        "expired session: 7"
    );

    let a = mgr.open(Some(10), 100);
    let b = mgr.open(Some(100), 100);
    assert_eq!(mgr.active_count(), 2);

    // Touch b so b is still active while a expires at t=115.
    assert!(mgr.get_mut(b, 115).is_ok());

    // Opening c at capacity evicts expired session a first, preserving b.
    let c = mgr.open(Some(100), 115);
    assert_eq!(mgr.active_count(), 2);
    assert_eq!(
        mgr.get_mut(a, 115).unwrap_err(),
        SessionLookupError::Unknown(a.0)
    );
    assert!(mgr.get_mut(b, 116).is_ok());
    assert!(mgr.get_mut(c, 117).is_ok());

    // At t=118 neither b (last_active=116) nor c (last_active=117) is expired;
    // opening d evicts oldest last_active_epoch_s (b).
    let d = mgr.open(Some(100), 118);
    assert_eq!(mgr.active_count(), 2);
    assert_eq!(
        mgr.get_mut(b, 118).unwrap_err(),
        SessionLookupError::Unknown(b.0)
    );
    assert!(mgr.get_mut(c, 118).is_ok());
    assert!(mgr.get_mut(d, 118).is_ok());

    // Closing removes session; second close returns Unknown.
    mgr.close(c).unwrap();
    assert_eq!(mgr.close(c), Err(SessionLookupError::Unknown(c.0)));
    assert_eq!(mgr.active_count(), 1);
    assert!(SessionManager::now_epoch_s() > 0);
}

#[test]
fn session_invalidate_if_identity_changed_and_continuity_broken_forces_full_resync() {
    let root = make_temp_dir("identity_resync");
    let mut session = SessionState::new("sess-resync");
    session.set_repo_identity("repo-a", 1, 100);
    session.set_repo_identity("repo-b", 1, 200);
    session.comp_cache.insert(
        "repo-a",
        "zincos_brief",
        "q".to_owned(),
        "cached-a".to_owned(),
        1,
        vec![],
    );
    session.comp_cache.insert(
        "repo-b",
        "zincos_brief",
        "q".to_owned(),
        "cached-b".to_owned(),
        1,
        vec![],
    );

    assert!(!session.is_resync_required("repo-a"));
    assert!(!session.invalidate_if_identity_changed("unknown-repo", 1, 100));
    assert!(!session.invalidate_if_identity_changed("repo-a", 1, 100));
    assert!(!session.is_resync_required("repo-a"));
    assert_eq!(session.comp_cache.stats().0, 2);

    // Changed fingerprint invalidates repo-a cache and marks resync required.
    assert!(session.invalidate_if_identity_changed("repo-a", 1, 999));
    assert!(session.is_resync_required("repo-a"));
    assert!(!session.is_resync_required("repo-b"));
    assert_eq!(
        session
            .comp_cache
            .get_if_fresh("repo-a", "zincos_brief", "q", 1, &root),
        None
    );
    assert_eq!(
        session
            .comp_cache
            .get_if_fresh("repo-b", "zincos_brief", "q", 1, &root),
        Some("cached-b".to_owned())
    );

    let items = vec![ScopedEvidenceInput {
        path: "src/lib.rs".to_owned(),
        symbol: Some("f".to_owned()),
        line_range: None,
        file_mtime_ns: Some(10),
        content_revision: 1,
        payload: "fn f() {}".to_owned(),
    }];
    let (_, p1, _) = compute_context_delta_checked(
        &session.ledger,
        "repo-a",
        1,
        0,
        None,
        false,
        false,
        None,
        &items,
    );
    session.ledger.commit_delivered(p1);

    // Even with matching ack_seq and force_full=false, continuity_broken forces Full + requires_resync.
    let continuity_broken = session.is_resync_required("repo-a");
    let (env, _, _) = compute_context_delta_checked(
        &session.ledger,
        "repo-a",
        1,
        1,
        Some(1),
        false,
        continuity_broken,
        None,
        &items,
    );
    assert_eq!(env.mode, DeltaMode::Full);
    assert!(env.requires_resync);
    assert_eq!(env.added.len(), 1);
    assert_eq!(env.unchanged_count, 0);

    assert!(session.clear_resync_required("repo-a"));
    assert!(!session.is_resync_required("repo-a"));
    assert!(!session.clear_resync_required("repo-a"));

    // Also test generation change triggers invalidation.
    session.mark_resync_required("repo-b");
    assert!(session.clear_resync_required("repo-b"));
    assert!(session.invalidate_if_identity_changed("repo-b", 2, 200));
    assert!(session.is_resync_required("repo-b"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn session_limits_saturation_and_eviction() {
    let clamped = SessionManager::with_limits(SessionLimits {
        max_sessions: 0,
        max_ledger_entries: 4,
        max_ledger_bytes: 128,
        default_ttl_secs: 90,
    });
    assert_eq!(clamped.limits().max_sessions, 1);
    assert_eq!(SessionLimits::default().max_sessions, 64);
    assert_eq!(SessionLimits::default().default_ttl_secs, 3600);

    let limits = SessionLimits {
        max_sessions: 2,
        max_ledger_entries: 2,
        max_ledger_bytes: 64,
        default_ttl_secs: 180,
    };
    let mut mgr = SessionManager::with_limits(limits);
    assert_eq!(mgr.limits(), limits);

    let s1 = mgr.open(None, 100);
    let s2 = mgr.open(None, 101);
    let s3 = mgr.open(None, 102);
    let s4 = mgr.open(None, 103);

    assert_eq!(mgr.active_count(), 2);
    assert_eq!(
        mgr.get_mut(s1, 103).unwrap_err(),
        SessionLookupError::Unknown(s1.0)
    );
    assert_eq!(
        mgr.get_mut(s2, 103).unwrap_err(),
        SessionLookupError::Unknown(s2.0)
    );

    // Verify ledger limits and default TTL propagated to active sessions.
    {
        let st3 = mgr.get_mut(s3, 104).unwrap();
        assert_eq!(st3.ttl_secs, 180);
        st3.ledger.record_query();
        st3.ledger
            .check_and_record("r", "a.rs", None, None, Some(1), 1, 32);
        st3.ledger
            .check_and_record("r", "b.rs", None, None, Some(1), 1, 32);
        st3.ledger
            .check_and_record("r", "c.rs", None, None, Some(1), 1, 32);
        let sum3 = st3.ledger.summary();
        assert!(sum3.entries <= 2);
        assert!(sum3.accounted_bytes <= 64);
        assert_eq!(sum3.evictions, 1);
    }
    {
        let st4 = mgr.get_mut(s4, 104).unwrap();
        st4.ledger.record_query();
        st4.ledger
            .check_and_record("r", "d.rs", None, None, Some(1), 1, 20);
    }

    let metrics = mgr.metrics();
    assert_eq!(metrics.active_sessions, 2);
    assert_eq!(metrics.total_opened, 4);
    assert_eq!(metrics.total_closed, 0);
    assert_eq!(metrics.total_expired, 0);
    assert_eq!(metrics.total_evicted, 2);
    assert_eq!(metrics.total_accounted_bytes, 64 + 20);
    assert_eq!(metrics.total_ledger_evictions, 1);
    assert_eq!(metrics.total_queries, 2);

    mgr.close(s4).unwrap();
    let after_close = mgr.metrics();
    assert_eq!(after_close.active_sessions, 1);
    assert_eq!(after_close.total_closed, 1);
}

#[test]
fn session_manager_expiration_tracks_metrics_and_explicit_error() {
    let mut mgr = SessionManager::with_limits(SessionLimits {
        max_sessions: 2,
        ..SessionLimits::default()
    });

    let s1 = mgr.open(Some(10), 100);
    let s2 = mgr.open(Some(50), 100);

    assert_eq!(
        mgr.get_mut(s1, 111).unwrap_err(),
        SessionLookupError::Expired(s1.0)
    );
    assert_eq!(mgr.active_count(), 1);
    assert!(mgr.get_mut(s2, 111).is_ok());

    let m = mgr.metrics();
    assert_eq!(m.active_sessions, 1);
    assert_eq!(m.total_opened, 2);
    assert_eq!(m.total_expired, 1);
    assert_eq!(m.total_evicted, 0);

    // Once removed as expired, subsequent lookup returns Unknown without double counting.
    assert_eq!(
        mgr.get_mut(s1, 112).unwrap_err(),
        SessionLookupError::Unknown(s1.0)
    );
    assert_eq!(mgr.metrics().total_expired, 1);
}

#[test]
fn session_manager_concurrent_threads_isolation_and_bounds() {
    use std::sync::Mutex;

    let limits = SessionLimits {
        max_sessions: 4,
        max_ledger_entries: 2,
        max_ledger_bytes: 100,
        default_ttl_secs: 600,
    };
    let mgr = Mutex::new(SessionManager::with_limits(limits));

    // Phase 1: 4 threads each own a distinct session within max_sessions=4, verifying zero leakage.
    std::thread::scope(|scope| {
        for tid in 0..4usize {
            let mgr_ref = &mgr;
            scope.spawn(move || {
                let sid = {
                    let mut guard = mgr_ref.lock().unwrap();
                    guard.open(None, 1000 + tid as u64)
                };
                let repo = format!("repo-{tid}");
                let other_repo = format!("repo-{}", (tid + 1) % 4);
                for step in 0..5u64 {
                    let mut guard = mgr_ref.lock().unwrap();
                    let st = guard.get_mut(sid, 1010 + step).unwrap();
                    assert_eq!(st.repo_generation(&other_repo), 0);
                    st.set_repo_generation(&repo, step + 1);
                    let seq = st.advance_seq();
                    assert_eq!(seq, ResponseSeq(step + 1));
                    st.ledger.record_query();
                    let path = format!("src/t{tid}_{step}.rs");
                    st.ledger
                        .check_and_record(&repo, &path, None, None, Some(1), step + 1, 40);
                    let summary = st.ledger.summary();
                    assert!(summary.entries <= limits.max_ledger_entries);
                    assert!(summary.accounted_bytes <= limits.max_ledger_bytes);
                }
            });
        }
    });

    let m1 = mgr.lock().unwrap().metrics();
    assert_eq!(m1.active_sessions, 4);
    assert_eq!(m1.total_opened, 4);
    assert_eq!(m1.total_queries, 20);
    assert!(m1.total_ledger_evictions >= 12);

    // Phase 2: 4 threads concurrently churn opens/gets/closes under saturation (max_sessions=4).
    std::thread::scope(|scope| {
        for tid in 0..4usize {
            let mgr_ref = &mgr;
            scope.spawn(move || {
                let mut owned_ids = Vec::new();
                for round in 0..4u64 {
                    let mut guard = mgr_ref.lock().unwrap();
                    let sid = guard.open(Some(50), 2000 + round * 10 + tid as u64);
                    owned_ids.push(sid);
                    if let Ok(st) = guard.get_mut(sid, 2005 + round * 10 + tid as u64) {
                        st.ledger.record_query();
                        st.ledger.check_and_record(
                            &format!("churn-{tid}"),
                            "f.rs",
                            None,
                            None,
                            Some(1),
                            1,
                            30,
                        );
                    }
                    assert!(guard.active_count() <= limits.max_sessions);
                }
                if let Some(last) = owned_ids.pop() {
                    let mut guard = mgr_ref.lock().unwrap();
                    let _ = guard.close(last);
                }
            });
        }
    });

    let m2 = mgr.lock().unwrap().metrics();
    assert!(m2.active_sessions <= limits.max_sessions);
    assert_eq!(m2.total_opened, 4 + 16);
    assert_eq!(
        m2.total_opened,
        m2.active_sessions as u64 + m2.total_closed + m2.total_expired + m2.total_evicted
    );
    assert!(m2.total_evicted > 0);
}
