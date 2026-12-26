use super::*;

#[test]
fn comp_cache_hit_and_index_gen_invalidation() {
    let root = make_temp_dir("comp_gen");
    let file_path = root.join("src_a.rs");
    fs::write(&file_path, b"fn a() {}\n").unwrap();
    let mtime = file_mtime_ns(&file_path);

    let mut cache = CompositionalCache::default();
    cache.insert(
        "repo-a",
        "zincos_brief",
        "auth".to_string(),
        "payload-1".to_string(),
        1,
        vec![("src_a.rs".to_string(), mtime)],
    );
    assert_eq!(cache.stats(), (1, 9, 0));

    assert_eq!(
        cache.get_if_fresh("repo-a", "zincos_brief", "auth", 1, &root),
        Some("payload-1".to_string())
    );
    assert_eq!(cache.stats(), (1, 9, 1));

    // Bumping index_gen invalidates and removes the stale entry.
    assert_eq!(
        cache.get_if_fresh("repo-a", "zincos_brief", "auth", 2, &root),
        None
    );
    assert_eq!(cache.stats(), (0, 0, 1));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn comp_cache_file_mtime_invalidation_and_invalidate_repo() {
    let root = make_temp_dir("comp_mtime");
    let file_path = root.join("lib.rs");
    fs::write(&file_path, b"v1").unwrap();
    let mtime_v1 = file_mtime_ns(&file_path);

    let mut cache = CompositionalCache::default();
    cache.insert(
        "repo-a",
        "zincos_ctx",
        "session".to_string(),
        "ctx-a".to_string(),
        5,
        vec![("lib.rs".to_string(), mtime_v1)],
    );
    cache.insert(
        "repo-b",
        "zincos_ctx",
        "session".to_string(),
        "ctx-b".to_string(),
        5,
        vec![],
    );

    assert_eq!(
        cache.get_if_fresh("repo-a", "zincos_ctx", "session", 5, &root),
        Some("ctx-a".to_string())
    );

    // Ensure mtime advances before rewriting.
    std::thread::sleep(std::time::Duration::from_millis(15));
    fs::write(&file_path, b"v2_modified").unwrap();
    assert_ne!(file_mtime_ns(&file_path), mtime_v1);

    assert_eq!(
        cache.get_if_fresh("repo-a", "zincos_ctx", "session", 5, &root),
        None
    );
    assert_eq!(cache.stats(), (1, 5, 1));

    cache.invalidate_repo("repo-b");
    assert_eq!(cache.stats(), (0, 0, 1));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn comp_cache_evicts_lowest_hit_on_entry_and_byte_caps() {
    let root = make_temp_dir("comp_evict");
    let mut cache = CompositionalCache::default();

    // Entry cap eviction: keep hot entry (hits == 2), evict zero-hit entry.
    cache.insert(
        "r",
        "tool",
        "hot".to_string(),
        "hot-payload".to_string(),
        1,
        vec![],
    );
    assert!(cache.get_if_fresh("r", "tool", "hot", 1, &root).is_some());
    assert!(cache.get_if_fresh("r", "tool", "hot", 1, &root).is_some());

    for i in 1..MAX_COMP_CACHE_ENTRIES {
        cache.insert("r", "tool", format!("k_{i}"), "x".to_string(), 1, vec![]);
    }
    assert_eq!(cache.stats().0, MAX_COMP_CACHE_ENTRIES);

    cache.insert(
        "r",
        "tool",
        "overflow".to_string(),
        "y".to_string(),
        1,
        vec![],
    );
    assert_eq!(cache.stats().0, MAX_COMP_CACHE_ENTRIES);
    assert!(cache.get_if_fresh("r", "tool", "hot", 1, &root).is_some());

    // Byte cap eviction: 1 MiB hot chunk + four 1 MiB chunks exceeds 4 MiB cap.
    let mut byte_cache = CompositionalCache::default();
    let one_mb = "a".repeat(1024 * 1024);
    byte_cache.insert("r", "t", "hot_mb".to_string(), one_mb.clone(), 1, vec![]);
    assert!(byte_cache
        .get_if_fresh("r", "t", "hot_mb", 1, &root)
        .is_some());

    for i in 0..4 {
        byte_cache.insert("r", "t", format!("mb_{i}"), one_mb.clone(), 1, vec![]);
    }
    let (entries, bytes, _) = byte_cache.stats();
    assert!(bytes <= MAX_COMP_CACHE_BYTES);
    assert_eq!(entries, 4);
    assert!(byte_cache
        .get_if_fresh("r", "t", "hot_mb", 1, &root)
        .is_some());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn task_memory_strict_cross_repo_isolation_and_overlap_recall() {
    let mut mem = TaskMemoryStore::default();
    let e_a1 = mem
        .add(
            "repo_a",
            "fix\tauth\ntoken",
            "verify jwt\nexpiry",
            vec!["src/auth.rs".to_string(), "src/jwt.rs".to_string()],
            1,
            None,
        )
        .unwrap();
    assert!(!e_a1.goal.contains('\t') && !e_a1.goal.contains('\n'));
    assert!(!e_a1.summary.contains('\n'));

    mem.add(
        "repo_a",
        "optimize graph scan",
        "fast mmap reader",
        vec!["src/graph.rs".to_string()],
        1,
        None,
    )
    .unwrap();

    mem.add(
        "repo_b",
        "fix auth token in repo_b",
        "jwt expiry repo_b",
        vec!["src/auth.rs".to_string()],
        2,
        None,
    )
    .unwrap();

    let hits_a = mem.recall("repo_a", "auth jwt token", 5, None);
    assert_eq!(hits_a.len(), 1);
    assert_eq!(hits_a[0].repo, "repo_a");
    assert_eq!(hits_a[0].id, e_a1.id);

    let hits_b = mem.recall("repo_b", "auth jwt token", 5, None);
    assert_eq!(hits_b.len(), 1);
    assert_eq!(hits_b[0].repo, "repo_b");

    let hits_empty = mem.recall("repo_c", "auth jwt token", 5, None);
    assert!(hits_empty.is_empty());
}

#[test]
fn task_memory_tsv_persistence_roundtrip_and_clear() {
    let dir = make_temp_dir("task_mem");
    let tsv = dir.join("task_mem.tsv");

    {
        let mut store = TaskMemoryStore::default();
        store
            .add(
                "repo_a",
                "session cache",
                "added compositional cache",
                vec!["src/session.rs".to_string(), "src/serve.rs".to_string()],
                3,
                Some(&tsv),
            )
            .unwrap();
        store
            .add(
                "repo_b",
                "session cache",
                "repo_b isolated note",
                vec!["src/other.rs".to_string()],
                7,
                Some(&tsv),
            )
            .unwrap();
    }

    // Reload in a fresh store instance.
    let mut reloaded = TaskMemoryStore::default();
    let recalled_a = reloaded.recall("repo_a", "compositional cache", 4, Some(&tsv));
    assert_eq!(recalled_a.len(), 1);
    assert_eq!(recalled_a[0].repo, "repo_a");
    assert_eq!(recalled_a[0].index_gen, 3);
    assert_eq!(
        recalled_a[0].paths,
        vec!["src/session.rs".to_string(), "src/serve.rs".to_string()]
    );

    // Clear repo_a while preserving repo_b on disk and in memory.
    reloaded.clear("repo_a", Some(&tsv)).unwrap();
    assert!(reloaded
        .recall("repo_a", "compositional cache", 4, Some(&tsv))
        .is_empty());

    let mut verify_b = TaskMemoryStore::default();
    assert!(verify_b
        .recall("repo_a", "compositional cache", 4, Some(&tsv))
        .is_empty());
    let recalled_b = verify_b.recall("repo_b", "session cache", 4, Some(&tsv));
    assert_eq!(recalled_b.len(), 1);
    assert_eq!(recalled_b[0].repo, "repo_b");
    assert_eq!(recalled_b[0].summary, "repo_b isolated note");

    // Ensure no leftover .tmp files remain.
    let entries: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!entries.iter().any(|n| n.contains(".tmp.")));

    let _ = fs::remove_dir_all(&dir);
}

