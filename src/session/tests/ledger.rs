use super::*;

#[test]
fn ledger_new_and_cached_tracks_bytes_saved() {
    let mut ledger = ContextLedger::default();

    let s1 = ledger.check_and_record(
        "repo-a",
        "src/lib.rs",
        Some("foo"),
        Some((10, 25)),
        Some(1000),
        1,
        512,
    );
    assert_eq!(s1, DeltaStatus::New);

    let s2 = ledger.check_and_record(
        "repo-a",
        "src/lib.rs",
        Some("foo"),
        Some((10, 25)),
        Some(1000),
        1,
        512,
    );
    assert_eq!(s2, DeltaStatus::Cached);

    let s3 = ledger.check_and_record(
        "repo-a",
        "src/lib.rs",
        Some("foo"),
        Some((10, 25)),
        Some(1000),
        1,
        512,
    );
    assert_eq!(s3, DeltaStatus::Cached);

    ledger.record_query();
    ledger.record_query();

    let summary = ledger.summary();
    assert_eq!(summary.entries, 1);
    assert_eq!(summary.bytes_delivered, 512);
    assert_eq!(summary.bytes_saved, 1024);
    assert_eq!(summary.queries_count, 2);

    let rec = ledger.records.values().next().unwrap();
    assert_eq!(rec.hits, 2);
    assert_eq!(rec.bytes_delivered, 512);
    assert_eq!(rec.id, "repo-a::src/lib.rs#foo@10-25");
}

#[test]
fn ledger_stale_file_mtime_and_stale_index_gen() {
    let mut ledger = ContextLedger::default();

    assert_eq!(
        ledger.check_and_record("r", "a.rs", None, None, Some(100), 1, 200),
        DeltaStatus::New
    );
    assert_eq!(
        ledger.check_and_record("r", "a.rs", None, None, Some(100), 1, 200),
        DeltaStatus::Cached
    );
    assert_eq!(
        ledger.check_and_record("r", "a.rs", None, None, Some(101), 1, 250),
        DeltaStatus::StaleFileMtime
    );
    assert_eq!(
        ledger.check_and_record("r", "a.rs", None, None, Some(101), 1, 250),
        DeltaStatus::Cached
    );
    assert_eq!(
        ledger.check_and_record("r", "a.rs", None, None, Some(101), 2, 300),
        DeltaStatus::StaleIndexGen
    );
    // Changing both index_gen and file_mtime_ns prioritizes StaleIndexGen.
    assert_eq!(
        ledger.check_and_record("r", "a.rs", None, None, Some(102), 3, 150),
        DeltaStatus::StaleIndexGen
    );

    let summary = ledger.summary();
    assert_eq!(summary.entries, 1);
    assert_eq!(summary.bytes_delivered, 200 + 250 + 300 + 150);
    assert_eq!(summary.bytes_saved, 200 + 250);
}

#[test]
fn ledger_evicts_lowest_hit_when_at_max_entries() {
    let mut ledger = ContextLedger::default();

    assert_eq!(
        ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
        DeltaStatus::New
    );
    assert_eq!(
        ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
        DeltaStatus::Cached
    );
    assert_eq!(
        ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
        DeltaStatus::Cached
    );

    for i in 1..MAX_LEDGER_ENTRIES {
        let path = format!("f_{i}.rs");
        assert_eq!(
            ledger.check_and_record("r", &path, None, None, Some(1), 1, 32),
            DeltaStatus::New
        );
    }
    assert_eq!(ledger.summary().entries, MAX_LEDGER_ENTRIES);

    assert_eq!(
        ledger.check_and_record("r", "overflow.rs", None, None, Some(1), 1, 32),
        DeltaStatus::New
    );
    assert_eq!(ledger.summary().entries, MAX_LEDGER_ENTRIES);

    // Hot entry (hits == 2) must survive eviction of a zero-hit entry.
    assert_eq!(
        ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
        DeltaStatus::Cached
    );
    assert_eq!(
        ledger.check_and_record("r", "overflow.rs", None, None, Some(1), 1, 32),
        DeltaStatus::Cached
    );
}

#[test]
fn file_mtime_ns_reads_existing_and_missing_files() {
    let missing = Path::new("/nonexistent_zincos_session_test_file_12345");
    assert_eq!(file_mtime_ns(missing), None);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_path = std::env::temp_dir().join(format!("zincos_session_test_{nanos}.tmp"));
    fs::write(&tmp_path, b"probe").unwrap();

    let mtime = file_mtime_ns(&tmp_path);
    assert!(mtime.is_some());
    assert!(mtime.unwrap() > 0);

    let _ = fs::remove_file(&tmp_path);
}

#[test]
fn ledger_tsv_save_and_load_roundtrip_preserves_cached() {
    let dir = make_temp_dir("ledger_tsv");
    let tsv = dir.join("nested").join("ledger.tsv");

    let mut ledger = ContextLedger::default();
    assert_eq!(
        ledger.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("parse_token"),
            Some((12, 48)),
            Some(1_700_000_000_123),
            3,
            512,
        ),
        DeltaStatus::New
    );
    assert_eq!(
        ledger.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("parse_token"),
            Some((12, 48)),
            Some(1_700_000_000_123),
            3,
            512,
        ),
        DeltaStatus::Cached
    );
    assert_eq!(
        ledger.check_and_record("repo-b", "src/main.rs", None, None, None, 1, 128),
        DeltaStatus::New
    );

    ledger.save_to_tsv(&tsv).unwrap();

    let leftover_tmp = fs::read_dir(tsv.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
    assert!(!leftover_tmp);

    let mut fresh = ContextLedger::default();
    assert_eq!(fresh.load_from_tsv(&dir.join("missing.tsv")).unwrap(), 0);
    let loaded = fresh.load_from_tsv(&tsv).unwrap();
    assert_eq!(loaded, 2);
    assert_eq!(fresh.summary().entries, 2);
    assert_eq!(fresh.summary().bytes_delivered, 640);

    assert_eq!(
        fresh.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("parse_token"),
            Some((12, 48)),
            Some(1_700_000_000_123),
            3,
            512,
        ),
        DeltaStatus::Cached
    );
    assert_eq!(
        fresh.check_and_record("repo-b", "src/main.rs", None, None, None, 1, 128),
        DeltaStatus::StaleFileMtime
    );
    assert_eq!(
        fresh.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("parse_token"),
            Some((12, 48)),
            Some(1_700_000_000_999),
            3,
            512,
        ),
        DeltaStatus::StaleFileMtime
    );
    assert_eq!(
        fresh.check_and_record("repo-b", "src/main.rs", None, None, None, 2, 128),
        DeltaStatus::StaleIndexGen
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ledger_tsv_load_respects_max_entries_and_skips_malformed() {
    let dir = make_temp_dir("ledger_cap");
    let tsv = dir.join("cap.tsv");

    let mut raw = String::from("malformed\trow\n\n");
    for i in 0..(MAX_LEDGER_ENTRIES + 5) {
        raw.push_str(&format!("r\tf_{i}.rs\t-\t-\t10\t1\t64\t0\n"));
    }
    fs::write(&tsv, raw).unwrap();

    let mut ledger = ContextLedger::default();
    let loaded = ledger.load_from_tsv(&tsv).unwrap();
    assert_eq!(loaded, MAX_LEDGER_ENTRIES);
    assert_eq!(ledger.summary().entries, MAX_LEDGER_ENTRIES);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fnv1a64_bytes_is_deterministic_and_delimited() {
    assert_eq!(fnv1a64_bytes(&[]), 0xcbf29ce484222325);

    let h1 = fnv1a64_bytes(&[b"repo_a", b"src/session.rs", b"1"]);
    let h2 = fnv1a64_bytes(&[b"repo_a", b"src/session.rs", b"1"]);
    assert_eq!(h1, h2);

    // 0xff delimiter prevents boundary collisions between adjacent slices.
    assert_ne!(fnv1a64_bytes(&[b"ab", b"c"]), fnv1a64_bytes(&[b"a", b"bc"]));
    assert_ne!(fnv1a64_bytes(&[b"a", b""]), fnv1a64_bytes(&[b"a"]));
    assert_ne!(
        fnv1a64_bytes(&[b"repo_a", b"repo_b"]),
        fnv1a64_bytes(&[b"repo_b", b"repo_a"])
    );
}

#[test]
fn ledger_inspect_delta_without_commit_records_nothing() {
    let mut ledger = ContextLedger::default();

    let (status1, pending1) = ledger.inspect_delta(
        "repo-a",
        "src/lib.rs",
        Some("foo"),
        Some((1, 10)),
        Some(100),
        7,
        1,
        256,
    );
    assert_eq!(status1, DeltaStatus::New);
    assert_eq!(ledger.summary(), LedgerSummary::default());
    assert!(!ledger.has_path("repo-a", "src/lib.rs"));

    // Inspecting again without committing still reports New and leaves ledger empty.
    let (status2, _pending2) = ledger.inspect_delta(
        "repo-a",
        "src/lib.rs",
        Some("foo"),
        Some((1, 10)),
        Some(100),
        7,
        1,
        256,
    );
    assert_eq!(status2, DeltaStatus::New);
    assert_eq!(ledger.summary(), LedgerSummary::default());

    // Committing the staged item records it cleanly.
    ledger.commit_delivered(vec![pending1]);
    let summary = ledger.summary();
    assert_eq!(summary.entries, 1);
    assert_eq!(summary.bytes_delivered, 256);
    assert_eq!(summary.accounted_bytes, 256);
    assert_eq!(summary.evictions, 0);
    assert!(ledger.has_path("repo-a", "src/lib.rs"));
}

#[test]
fn ledger_with_limits_byte_budget_eviction_and_oversized_item() {
    let mut ledger = ContextLedger::with_limits(100, 200);

    // Hot entry (80 bytes, 2 hits) should survive byte-budget evictions.
    let (s_hot, p_hot) = ledger.inspect_delta("r", "hot.rs", None, None, Some(1), 1, 1, 80);
    assert_eq!(s_hot, DeltaStatus::New);
    ledger.commit_delivered(vec![p_hot]);

    for _ in 0..2 {
        let (s_hit, p_hit) = ledger.inspect_delta("r", "hot.rs", None, None, Some(1), 1, 1, 80);
        assert_eq!(s_hit, DeltaStatus::Cached);
        ledger.commit_delivered(vec![p_hit]);
    }

    // Cold entry (80 bytes, 0 hits): total 160 <= 200.
    let (_, p_cold1) = ledger.inspect_delta("r", "cold1.rs", None, None, Some(1), 1, 1, 80);
    ledger.commit_delivered(vec![p_cold1]);
    assert_eq!(ledger.summary().accounted_bytes, 160);
    assert_eq!(ledger.summary().evictions, 0);

    // Adding another 80-byte entry (160 + 80 = 240 > 200) must evict cold1.rs.
    let (_, p_cold2) = ledger.inspect_delta("r", "cold2.rs", None, None, Some(1), 1, 1, 80);
    ledger.commit_delivered(vec![p_cold2]);

    let summary = ledger.summary();
    assert!(summary.accounted_bytes <= 200);
    assert_eq!(summary.accounted_bytes, 160);
    assert_eq!(summary.entries, 2);
    assert!(summary.evictions >= 1);
    assert_eq!(summary.evictions, 1);
    assert!(!ledger.has_path("r", "cold1.rs"));
    assert!(ledger.has_path("r", "hot.rs"));
    assert!(ledger.has_path("r", "cold2.rs"));

    // Single item exceeding max_bytes (250 > 200) is skipped from storage.
    let (s_huge, p_huge) = ledger.inspect_delta("r", "huge.rs", None, None, Some(1), 1, 1, 250);
    assert_eq!(s_huge, DeltaStatus::New);
    ledger.commit_delivered(vec![p_huge]);
    assert!(ledger.summary().accounted_bytes <= 200);
    assert!(!ledger.has_path("r", "huge.rs"));
}

#[test]
fn ledger_content_revision_mismatch_invalidates_cached() {
    let mut ledger = ContextLedger::default();

    let (s1, p1) = ledger.inspect_delta(
        "repo-a",
        "src/session.rs",
        Some("inspect_delta"),
        Some((10, 40)),
        Some(5000),
        42,
        3,
        300,
    );
    assert_eq!(s1, DeltaStatus::New);
    ledger.commit_delivered(vec![p1]);

    // Exact same mtime, index_gen, and content_revision -> Cached.
    let (s2, p2) = ledger.inspect_delta(
        "repo-a",
        "src/session.rs",
        Some("inspect_delta"),
        Some((10, 40)),
        Some(5000),
        42,
        3,
        300,
    );
    assert_eq!(s2, DeltaStatus::Cached);
    ledger.commit_delivered(vec![p2]);

    // Same mtime and index_gen, but changed content_revision -> invalidated (not Cached).
    let (s3, p3) = ledger.inspect_delta(
        "repo-a",
        "src/session.rs",
        Some("inspect_delta"),
        Some((10, 40)),
        Some(5000),
        43,
        3,
        320,
    );
    assert_eq!(s3, DeltaStatus::StaleFileMtime);
    ledger.commit_delivered(vec![p3]);

    // Matching updated content_revision -> Cached again.
    let (s4, p4) = ledger.inspect_delta(
        "repo-a",
        "src/session.rs",
        Some("inspect_delta"),
        Some((10, 40)),
        Some(5000),
        43,
        3,
        320,
    );
    assert_eq!(s4, DeltaStatus::Cached);
    ledger.commit_delivered(vec![p4]);

    let summary = ledger.summary();
    assert_eq!(summary.entries, 1);
    assert_eq!(summary.bytes_delivered, 620);
    assert_eq!(summary.bytes_saved, 620);
    assert_eq!(summary.accounted_bytes, 620);
}

#[test]
fn ledger_invalidate_path_and_repo_update_accounted_bytes_and_tsv_revision() {
    let mut ledger = ContextLedger::default();
    let (_, p1) = ledger.inspect_delta("repo-a", "a.rs", None, None, Some(1), 11, 1, 100);
    let (_, p2) = ledger.inspect_delta("repo-a", "b.rs", None, None, Some(1), 22, 1, 150);
    let (_, p3) = ledger.inspect_delta("repo-b", "c.rs", None, None, Some(1), 33, 1, 200);
    ledger.commit_delivered(vec![p1, p2, p3]);
    assert_eq!(ledger.summary().accounted_bytes, 450);

    ledger.invalidate_path("repo-a", "a.rs");
    assert!(!ledger.has_path("repo-a", "a.rs"));
    assert!(ledger.has_path("repo-a", "b.rs"));
    assert_eq!(ledger.summary().accounted_bytes, 350);

    let dir = make_temp_dir("ledger_rev_tsv");
    let tsv = dir.join("rev.tsv");
    ledger.save_to_tsv(&tsv).unwrap();

    let mut loaded = ContextLedger::default();
    assert_eq!(loaded.load_from_tsv(&tsv).unwrap(), 2);
    assert_eq!(loaded.summary().accounted_bytes, 350);
    // Matching content_revision 22 -> Cached; mismatched -> stale.
    let (s_match, _) = loaded.inspect_delta("repo-a", "b.rs", None, None, Some(1), 22, 1, 150);
    assert_eq!(s_match, DeltaStatus::Cached);
    let (s_diff, _) = loaded.inspect_delta("repo-a", "b.rs", None, None, Some(1), 99, 1, 150);
    assert_eq!(s_diff, DeltaStatus::StaleFileMtime);

    loaded.invalidate_repo("repo-a");
    assert_eq!(loaded.summary().accounted_bytes, 200);
    loaded.invalidate_repo("repo-b");
    assert_eq!(loaded.summary().accounted_bytes, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_content_revision_returns_hash_and_none_on_removed_file() {
    let dir = make_temp_dir("content_rev");
    let file_path = dir.join("sample.rs");

    assert_eq!(file_content_revision(&file_path), None);

    fs::write(&file_path, b"pub fn alpha() {}\n").unwrap();
    let rev1 = file_content_revision(&file_path);
    assert_eq!(rev1, Some(fnv1a64_bytes(&[b"pub fn alpha() {}\n"])));

    fs::write(&file_path, b"pub fn beta() {}\n").unwrap();
    let rev2 = file_content_revision(&file_path);
    assert!(rev2.is_some());
    assert_ne!(rev1, rev2);

    fs::remove_file(&file_path).unwrap();
    assert_eq!(file_content_revision(&file_path), None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ledger_missing_file_mtime_none_never_cached() {
    let mut ledger = ContextLedger::default();

    let (s1, p1) = ledger.inspect_delta("repo-a", "gone.rs", None, None, Some(100), 11, 1, 64);
    assert_eq!(s1, DeltaStatus::New);
    ledger.commit_delivered(vec![p1]);

    let (s2, p2) = ledger.inspect_delta("repo-a", "gone.rs", None, None, None, 11, 1, 64);
    assert_eq!(s2, DeltaStatus::StaleFileMtime);
    ledger.commit_delivered(vec![p2]);

    // Even when the previously stored record also had `file_mtime_ns: None`,
    // a subsequent lookup with `None` must never return `Cached`.
    let (s3, _) = ledger.inspect_delta("repo-a", "gone.rs", None, None, None, 11, 1, 64);
    assert_eq!(s3, DeltaStatus::StaleFileMtime);
}

#[test]
fn ledger_same_mtime_edit_with_changed_content_revision_invalidates_cached() {
    let dir = make_temp_dir("same_mtime_rev");
    let file_path = dir.join("mod.rs");
    fs::write(&file_path, b"fn v1() {}").unwrap();

    let fixed_mtime = Some(1_700_000_000_000u128);
    let rev1 = file_content_revision(&file_path).unwrap();

    let mut ledger = ContextLedger::default();
    let (s1, p1) = ledger.inspect_delta("repo-a", "mod.rs", None, None, fixed_mtime, rev1, 1, 10);
    assert_eq!(s1, DeltaStatus::New);
    ledger.commit_delivered(vec![p1]);

    let (s2, p2) = ledger.inspect_delta("repo-a", "mod.rs", None, None, fixed_mtime, rev1, 1, 10);
    assert_eq!(s2, DeltaStatus::Cached);
    ledger.commit_delivered(vec![p2]);

    fs::write(&file_path, b"fn v2() {}").unwrap();
    let rev2 = file_content_revision(&file_path).unwrap();
    assert_ne!(rev1, rev2);

    let (s3, _) = ledger.inspect_delta("repo-a", "mod.rs", None, None, fixed_mtime, rev2, 1, 10);
    assert_eq!(s3, DeltaStatus::StaleFileMtime);

    let _ = fs::remove_dir_all(&dir);
}

/// The repo half of an evidence id is the one part a caller could not type back: it was
/// the absolute root, next to a relative `path` for the same file.
#[test]
fn an_evidence_id_names_the_repo_the_way_a_caller_would() {
    let cwd = std::env::current_dir().unwrap();
    let here = cwd.to_string_lossy().to_string();
    assert_eq!(
        format_evidence_id(&here, "src/lib.rs", None, None),
        ".::src/lib.rs"
    );
    assert_eq!(
        format_evidence_id("/tmp/another-tree", "src/lib.rs", Some("f"), Some((3, 4))),
        "another-tree::src/lib.rs#f@3-4"
    );
    // Nothing to shorten is not a reason to invent a name.
    assert_eq!(
        format_evidence_id("", "src/lib.rs", None, None),
        ".::src/lib.rs"
    );
}
