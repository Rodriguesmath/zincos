use super::*;

#[test]
fn context_delta_full_to_delta_and_state_equivalence() {
    use std::collections::BTreeMap;

    let mut ledger = ContextLedger::default();
    let initial = vec![
        ScopedEvidenceInput {
            path: "src/a.rs".to_owned(),
            symbol: Some("alpha".to_owned()),
            line_range: Some((1, 10)),
            file_mtime_ns: Some(100),
            content_revision: 1,
            payload: "fn alpha() {}\n".to_owned(),
        },
        ScopedEvidenceInput {
            path: "src/b.rs".to_owned(),
            symbol: None,
            line_range: None,
            file_mtime_ns: Some(200),
            content_revision: 1,
            payload: "pub struct B;\n".to_owned(),
        },
    ];

    let (env1, pending1, rem1) = compute_context_delta(
        &ledger,
        "repo",
        1,
        0,
        None,
        true,
        Some("scope-main"),
        &initial,
    );
    assert_eq!(env1.protocol_version, CONTEXT_DELTA_PROTOCOL_VERSION);
    assert_eq!(env1.generation, 1);
    assert_eq!(env1.sequence, 1);
    assert_eq!(env1.mode, DeltaMode::Full);
    assert!(!env1.requires_resync);
    assert_eq!(env1.added.len(), 2);
    assert!(env1.updated.is_empty());
    assert!(env1.removed.is_empty());
    assert_eq!(env1.unchanged_count, 0);
    assert!(rem1.is_empty());

    let mut client_view: BTreeMap<String, (String, Option<String>, u64, String)> =
        BTreeMap::new();
    let apply_env = |view: &mut BTreeMap<String, (String, Option<String>, u64, String)>,
                     env: &DeltaEnvelope| {
        if env.mode == DeltaMode::Full {
            view.clear();
        }
        for item in &env.added {
            view.insert(
                item.id.clone(),
                (
                    item.path.clone(),
                    item.symbol.clone(),
                    item.revision,
                    item.payload.clone(),
                ),
            );
        }
        for item in &env.updated {
            view.insert(
                item.id.clone(),
                (
                    item.path.clone(),
                    item.symbol.clone(),
                    item.revision,
                    item.payload.clone(),
                ),
            );
        }
        for id in &env.removed {
            view.remove(id);
        }
    };

    apply_env(&mut client_view, &env1);
    ledger.commit_delivered(pending1);
    ledger.remove_keys(&rem1);

    // Next turn: a.rs unchanged, b.rs updated, c.rs added.
    let next = vec![
        initial[0].clone(),
        ScopedEvidenceInput {
            path: "src/b.rs".to_owned(),
            symbol: None,
            line_range: None,
            file_mtime_ns: Some(250),
            content_revision: 2,
            payload: "pub struct B { x: i32 }\n".to_owned(),
        },
        ScopedEvidenceInput {
            path: "src/c.rs".to_owned(),
            symbol: Some("gamma\"quoted\n".to_owned()),
            line_range: None,
            file_mtime_ns: Some(300),
            content_revision: 1,
            payload: "let s = \"hi\\n\";\n".to_owned(),
        },
    ];

    let (env2, pending2, rem2) = compute_context_delta(
        &ledger,
        "repo",
        1,
        env1.sequence,
        Some(env1.sequence),
        false,
        Some("scope-main"),
        &next,
    );
    assert_eq!(env2.sequence, 2);
    assert_eq!(env2.mode, DeltaMode::Delta);
    assert!(!env2.requires_resync);
    assert_eq!(env2.unchanged_count, 1);
    assert_eq!(env2.added.len(), 1);
    assert_eq!(env2.added[0].path, "src/c.rs");
    assert_eq!(env2.updated.len(), 1);
    assert_eq!(env2.updated[0].path, "src/b.rs");
    assert!(env2.removed.is_empty());
    assert!(rem2.is_empty());

    // Verify valid RFC 8259 JSON serialization with escaping.
    let json_text = env2.to_json();
    let parsed = crate::json::parse(&json_text).expect("valid delta JSON");
    assert_eq!(parsed.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        parsed.get("scope").and_then(|v| v.as_str()),
        Some("scope-main")
    );
    assert_eq!(
        parsed.get("unchanged_count").and_then(|v| v.as_usize()),
        Some(1)
    );
    assert_eq!(
        parsed.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    let crate::json::Value::Arr(added_arr) = parsed.get("added").expect("added array") else {
        panic!("expected added array");
    };
    assert_eq!(
        added_arr[0].get("symbol").and_then(|v| v.as_str()),
        Some("gamma\"quoted\n")
    );

    apply_env(&mut client_view, &env2);
    ledger.commit_delivered(pending2);
    ledger.remove_keys(&rem2);

    let expected: BTreeMap<String, (String, Option<String>, u64, String)> = next
        .iter()
        .map(|item| {
            let id = format_evidence_id(
                "repo",
                &item.path,
                item.symbol.as_deref(),
                item.line_range,
            );
            (
                id,
                (
                    item.path.clone(),
                    item.symbol.clone(),
                    item.content_revision,
                    item.payload.clone(),
                ),
            )
        })
        .collect();
    assert_eq!(client_view, expected);
}

#[test]
fn context_delta_ack_seq_mismatch_triggers_resync_full() {
    let mut ledger = ContextLedger::default();
    let items = vec![ScopedEvidenceInput {
        path: "src/lib.rs".to_owned(),
        symbol: Some("f".to_owned()),
        line_range: None,
        file_mtime_ns: Some(10),
        content_revision: 1,
        payload: "fn f() {}".to_owned(),
    }];

    let (env1, p1, _) =
        compute_context_delta(&ledger, "repo", 1, 0, None, false, None, &items);
    assert_eq!(env1.sequence, 1);
    assert_eq!(env1.mode, DeltaMode::Delta);
    assert!(!env1.requires_resync);
    ledger.commit_delivered(p1);

    // Missing ack_seq when current_seq > 0 -> requires_resync + Full.
    let (env_lost, p_lost, _) =
        compute_context_delta(&ledger, "repo", 1, 1, None, false, None, &items);
    assert_eq!(env_lost.sequence, 2);
    assert_eq!(env_lost.mode, DeltaMode::Full);
    assert!(env_lost.requires_resync);
    assert_eq!(env_lost.added.len(), 1);
    assert_eq!(env_lost.unchanged_count, 0);
    assert_eq!(p_lost.len(), 1);

    // Stale ack_seq != current_seq -> requires_resync + Full.
    let (env_stale, _, _) =
        compute_context_delta(&ledger, "repo", 1, 2, Some(1), false, None, &items);
    assert_eq!(env_stale.sequence, 3);
    assert_eq!(env_stale.mode, DeltaMode::Full);
    assert!(env_stale.requires_resync);
    assert_eq!(env_stale.added.len(), 1);

    let parsed = crate::json::parse(&env_stale.to_json()).expect("valid resync JSON");
    assert_eq!(parsed.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(
        parsed.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(parsed.get("scope"), Some(&crate::json::Value::Null));
}

#[test]
fn context_delta_removed_emitted_only_when_scoped() {
    let mut ledger = ContextLedger::default();
    let a = ScopedEvidenceInput {
        path: "a.rs".to_owned(),
        symbol: None,
        line_range: None,
        file_mtime_ns: Some(1),
        content_revision: 1,
        payload: "a".to_owned(),
    };
    let b = ScopedEvidenceInput {
        path: "b.rs".to_owned(),
        symbol: None,
        line_range: None,
        file_mtime_ns: Some(2),
        content_revision: 1,
        payload: "b".to_owned(),
    };

    // Populate ledger under scope "q1" with [a, b].
    let (env1, p1, r1) = compute_context_delta(
        &ledger,
        "repo",
        1,
        0,
        None,
        true,
        Some("q1"),
        &[a.clone(), b.clone()],
    );
    ledger.commit_delivered(p1);
    ledger.remove_keys(&r1);
    assert_eq!(ledger.summary().entries, 2);

    // Unscoped query containing only [a]: `removed` MUST be empty.
    let (env_unscoped, _, rem_unscoped) = compute_context_delta(
        &ledger,
        "repo",
        1,
        env1.sequence,
        Some(env1.sequence),
        false,
        None,
        std::slice::from_ref(&a),
    );
    assert!(env_unscoped.removed.is_empty());
    assert!(rem_unscoped.is_empty());

    // Scoped query ("q1") containing only [a]: `b.rs` MUST be in `removed` and `removed_keys`.
    let (env_scoped, p_scoped, rem_scoped) = compute_context_delta(
        &ledger,
        "repo",
        1,
        env1.sequence,
        Some(env1.sequence),
        false,
        Some("q1"),
        std::slice::from_ref(&a),
    );
    assert_eq!(env_scoped.removed, vec!["repo::b.rs".to_owned()]);
    assert_eq!(rem_scoped.len(), 1);
    assert_eq!(env_scoped.unchanged_count, 1);

    ledger.commit_delivered(p_scoped);
    ledger.remove_keys(&rem_scoped);
    assert!(ledger.has_path("repo", "a.rs"));
    assert!(!ledger.has_path("repo", "b.rs"));
    assert_eq!(ledger.summary().accounted_bytes, 1);
}

#[test]
fn gate2_adversarial_eviction_replay_and_overlapping_scopes() {
    let make_item = |path: &str, mtime: u128, payload: &str| ScopedEvidenceInput {
        path: path.to_owned(),
        symbol: None,
        line_range: None,
        file_mtime_ns: Some(mtime),
        content_revision: 1,
        payload: payload.to_owned(),
    };

    // 1. Evicted evidence never yields false unchanged.
    let mut ledger = ContextLedger::with_limits(2, 1024);
    let item_a = make_item("a.rs", 10, "fn a() {}");
    let item_b = make_item("b.rs", 20, "fn b() {}");
    let item_c = make_item("c.rs", 30, "fn c() {}");

    let (env1, p1, r1) = compute_context_delta_checked(
        &ledger,
        "repo",
        1,
        0,
        None,
        false,
        false,
        None,
        &[item_a.clone(), item_b.clone()],
    );
    assert_eq!(env1.added.len(), 2);
    ledger.commit_delivered(p1);
    ledger.remove_keys(&r1);

    // Bump item_b hits so item_a is deterministically evicted when item_c arrives.
    let (env2, p2, r2) = compute_context_delta_checked(
        &ledger,
        "repo",
        1,
        1,
        Some(1),
        false,
        false,
        None,
        std::slice::from_ref(&item_b),
    );
    assert_eq!(env2.unchanged_count, 1);
    ledger.commit_delivered(p2);
    ledger.remove_keys(&r2);

    let (env3, p3, r3) = compute_context_delta_checked(
        &ledger,
        "repo",
        1,
        2,
        Some(2),
        false,
        false,
        None,
        std::slice::from_ref(&item_c),
    );
    assert_eq!(env3.added.len(), 1);
    ledger.commit_delivered(p3);
    ledger.remove_keys(&r3);

    assert_eq!(ledger.summary().entries, 2);
    assert_eq!(ledger.summary().evictions, 1);
    assert!(!ledger.has_path("repo", "a.rs"));
    assert!(ledger.has_path("repo", "b.rs"));
    assert!(ledger.has_path("repo", "c.rs"));

    let (env_evicted, _, _) = compute_context_delta_checked(
        &ledger,
        "repo",
        1,
        3,
        Some(3),
        false,
        false,
        None,
        std::slice::from_ref(&item_a),
    );
    assert_eq!(env_evicted.mode, DeltaMode::Delta);
    assert!(!env_evicted.requires_resync);
    assert_eq!(env_evicted.unchanged_count, 0);
    assert!(env_evicted.updated.is_empty());
    assert_eq!(env_evicted.added.len(), 1);
    assert_eq!(env_evicted.added[0].path, "a.rs");

    // 2. Overlapping scopes ("s1" vs "s2"): zero cross-scope deletion.
    let mut scoped_ledger = ContextLedger::default();
    let (_, p_s1, r_s1) = compute_context_delta_checked(
        &scoped_ledger,
        "repo",
        1,
        0,
        None,
        false,
        false,
        Some("s1"),
        std::slice::from_ref(&item_a),
    );
    scoped_ledger.commit_delivered(p_s1);
    scoped_ledger.remove_keys(&r_s1);

    let (_, p_s2, r_s2) = compute_context_delta_checked(
        &scoped_ledger,
        "repo",
        1,
        1,
        Some(1),
        false,
        false,
        Some("s2"),
        std::slice::from_ref(&item_a),
    );
    scoped_ledger.commit_delivered(p_s2);
    scoped_ledger.remove_keys(&r_s2);

    let (env_s1_upd, p_s1_upd, r_s1_upd) = compute_context_delta_checked(
        &scoped_ledger,
        "repo",
        1,
        2,
        Some(2),
        false,
        false,
        Some("s1"),
        std::slice::from_ref(&item_b),
    );
    assert_eq!(env_s1_upd.removed, vec!["repo::a.rs".to_owned()]);
    assert_eq!(env_s1_upd.added.len(), 1);
    assert_eq!(env_s1_upd.added[0].path, "b.rs");
    scoped_ledger.commit_delivered(p_s1_upd);
    scoped_ledger.remove_keys(&r_s1_upd);

    let (env_s2_after, _, _) = compute_context_delta_checked(
        &scoped_ledger,
        "repo",
        1,
        3,
        Some(3),
        false,
        false,
        Some("s2"),
        std::slice::from_ref(&item_a),
    );
    assert_eq!(env_s2_after.mode, DeltaMode::Delta);
    assert!(!env_s2_after.requires_resync);
    assert_eq!(env_s2_after.unchanged_count, 1);
    assert!(env_s2_after.removed.is_empty());
    assert!(env_s2_after.added.is_empty());

    let (env_s1_next, _, _) = compute_context_delta_checked(
        &scoped_ledger,
        "repo",
        1,
        4,
        Some(4),
        false,
        false,
        Some("s1"),
        std::slice::from_ref(&item_b),
    );
    assert!(env_s1_next.removed.is_empty());
    assert_eq!(env_s1_next.unchanged_count, 1);

    // 3. ACK variants (absent, delayed/replay, future/invalid) at current_seq == 2.
    for ack in [None, Some(1), Some(99)] {
        let (env_ack, _, _) = compute_context_delta_checked(
            &scoped_ledger,
            "repo",
            1,
            2,
            ack,
            false,
            false,
            None,
            std::slice::from_ref(&item_a),
        );
        assert!(env_ack.requires_resync);
        assert_eq!(env_ack.mode, DeltaMode::Full);
        assert_eq!(env_ack.sequence, 3);
        assert_eq!(env_ack.unchanged_count, 0);
        assert_eq!(env_ack.added.len(), 1);
    }
}
