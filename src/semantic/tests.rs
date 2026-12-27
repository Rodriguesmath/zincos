use super::codec::{
    decode, encode, load, save_atomic, CodecError, SEM_MAGIC, SEM_SCHEMA_VER_V1 as SEM_SCHEMA_VER,
};
use super::identity::{
    FileId, FileRecord, RepoId, SemanticSymbolKind, SemanticSymbolTable, StringId, SymbolId,
    SymbolIdentity, SYM_FLAG_DECL_ONLY, SYM_FLAG_HAS_DEFAULT_BODY, SYM_FLAG_IS_IMPL,
    SYM_FLAG_IS_TRAIT_IMPL,
};
use super::{build_full, update_incremental};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("zincos_sem_{label}_{pid}_{nanos}_{seq}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&full, content).expect("write fixture file");
    }

    fn remove(&self, rel: &str) {
        let full = self.path.join(rel);
        fs::remove_file(&full).expect("remove fixture file");
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn all_canonical_keys(table: &SemanticSymbolTable) -> Vec<String> {
    (0..table.symbols.len())
        .map(|i| table.canonical_key(SymbolId(i as u32)))
        .collect()
}

fn owner_name<'a>(table: &'a SemanticSymbolTable, sym: &SymbolIdentity) -> Option<&'a str> {
    let oid = sym.owner?;
    let osym = table.symbol(oid)?;
    Some(table.str(osym.name))
}

fn owner_kind(table: &SemanticSymbolTable, sym: &SymbolIdentity) -> Option<SemanticSymbolKind> {
    let oid = sym.owner?;
    let osym = table.symbol(oid)?;
    Some(osym.kind)
}

#[test]
fn fixture_1_two_modules_with_new() {
    let tmp = TempDir::new("f1_two_mods_new");
    tmp.write("src/a.rs", "pub fn new() -> u32 { 1 }\n");
    tmp.write("src/b.rs", "pub fn new() -> u32 { 2 }\n");
    tmp.write(
        "src/lib.rs",
        "mod a;\nmod b;\nmod m1 { pub fn new() -> u32 { 3 } }\nmod m2 { pub fn new() -> u32 { 4 } }\n",
    );

    let table = build_full(tmp.path(), "f1").expect("build_full");
    table.verify_no_collisions().expect("no collisions");

    let news = table.find_by_name("new");
    assert_eq!(news.len(), 4, "expected 4 distinct fn new() symbols");

    let ids: HashSet<SymbolId> = news.iter().copied().collect();
    assert_eq!(ids.len(), 4);

    let keys: HashSet<String> = news.iter().map(|&id| table.canonical_key(id)).collect();
    assert_eq!(keys.len(), 4);

    let mod_paths: HashSet<&str> = news
        .iter()
        .map(|&id| table.str(table.symbol(id).unwrap().module_path))
        .collect();
    assert!(mod_paths.contains("crate::a"));
    assert!(mod_paths.contains("crate::b"));
    assert!(mod_paths.contains("crate::m1"));
    assert!(mod_paths.contains("crate::m2"));
}

#[test]
fn fixture_2_two_types_with_render() {
    let tmp = TempDir::new("f2_two_types_render");
    tmp.write(
        "src/ui.rs",
        r#"
pub struct Button;
pub struct Canvas;

impl Button {
    pub fn render(&self) {}
}

impl Canvas {
    pub fn render(&self) {}
}
"#,
    );

    let table = build_full(tmp.path(), "f2").expect("build_full");
    table.verify_no_collisions().expect("no collisions");

    let renders = table.find_by_name("render");
    assert_eq!(renders.len(), 2);

    let mut owners = HashSet::new();
    for sid in renders {
        let sym = table.symbol(sid).unwrap();
        assert_eq!(sym.kind, SemanticSymbolKind::ImplMethod);
        assert_ne!(sym.flags & SYM_FLAG_IS_IMPL, 0);
        let oid = sym.owner.expect("ImplMethod must have owner");
        let oname = owner_name(&table, sym).unwrap();
        assert_eq!(owner_kind(&table, sym), Some(SemanticSymbolKind::Impl));
        assert!(oname == "Button" || oname == "Canvas");
        owners.insert(oid);
    }
    assert_eq!(
        owners.len(),
        2,
        "Button and Canvas impl owners must be distinct"
    );
}

#[test]
fn fixture_3_trait_decoder_and_impls() {
    let tmp = TempDir::new("f3_trait_decoder");
    tmp.write(
        "src/codec.rs",
        r#"
pub trait Decoder {
    fn decode(&self);
}

pub struct H264;
pub struct VP9;

impl Decoder for H264 {
    fn decode(&self) {}
}

impl Decoder for VP9 {
    fn decode(&self) {}
}
"#,
    );

    let table = build_full(tmp.path(), "f3").expect("build_full");
    table.verify_no_collisions().expect("no collisions");

    let decodes = table.find_by_name("decode");
    assert_eq!(decodes.len(), 3, "trait decl + 2 trait impl methods");

    let mut trait_decl_count = 0usize;
    let mut trait_impl_owners = HashSet::new();
    let mut trait_impl_names = HashSet::new();

    for sid in decodes {
        let sym = table.symbol(sid).unwrap();
        match sym.kind {
            SemanticSymbolKind::TraitMethod => {
                trait_decl_count += 1;
                assert_ne!(sym.flags & SYM_FLAG_DECL_ONLY, 0);
                assert_eq!(owner_name(&table, sym), Some("Decoder"));
                assert_eq!(owner_kind(&table, sym), Some(SemanticSymbolKind::Trait));
            }
            SemanticSymbolKind::TraitImplMethod => {
                assert_ne!(sym.flags & SYM_FLAG_IS_TRAIT_IMPL, 0);
                let oid = sym
                    .owner
                    .expect("TraitImplMethod must have TraitImpl owner");
                assert_eq!(owner_kind(&table, sym), Some(SemanticSymbolKind::TraitImpl));
                trait_impl_owners.insert(oid);
                trait_impl_names.insert(owner_name(&table, sym).unwrap().to_string());
            }
            other => panic!("unexpected symbol kind for decode: {other:?}"),
        }
    }

    assert_eq!(trait_decl_count, 1);
    assert_eq!(trait_impl_owners.len(), 2);
    assert!(trait_impl_names.contains("<H264 as Decoder>"));
    assert!(trait_impl_names.contains("<VP9 as Decoder>"));
}

#[test]
fn fixture_4_same_struct_in_distinct_modules() {
    let tmp = TempDir::new("f4_same_struct_mods");
    tmp.write("src/net.rs", "pub struct Config { pub port: u16 }\n");
    tmp.write("src/db.rs", "pub struct Config { pub url: String }\n");
    tmp.write(
        "src/lib.rs",
        "mod net;\nmod db;\nmod alpha { pub struct Config { pub a: u8 } }\nmod beta { pub struct Config { pub b: u8 } }\n",
    );

    let table = build_full(tmp.path(), "f4").expect("build_full");
    table.verify_no_collisions().expect("no collisions");

    let configs: Vec<SymbolId> = table
        .find_by_name("Config")
        .into_iter()
        .filter(|&id| table.symbol(id).unwrap().kind == SemanticSymbolKind::Struct)
        .collect();
    assert_eq!(configs.len(), 4);

    let mod_paths: HashSet<&str> = configs
        .iter()
        .map(|&id| table.str(table.symbol(id).unwrap().module_path))
        .collect();
    assert_eq!(mod_paths.len(), 4);
    assert!(mod_paths.contains("crate::net"));
    assert!(mod_paths.contains("crate::db"));
    assert!(mod_paths.contains("crate::alpha"));
    assert!(mod_paths.contains("crate::beta"));

    let owners: HashSet<Option<SymbolId>> = configs
        .iter()
        .map(|&id| table.symbol(id).unwrap().owner)
        .collect();
    assert_eq!(owners.len(), 4);
}

#[test]
fn fixture_5_trait_default_method_not_overridden() {
    let tmp = TempDir::new("f5_trait_default");
    tmp.write(
        "src/codec.rs",
        r#"
pub trait Codec {
    fn name(&self) -> &'static str { "default" }
    fn decode(&self);
}

pub struct Dummy;

impl Codec for Dummy {
    fn decode(&self) {}
}
"#,
    );

    let table = build_full(tmp.path(), "f5").expect("build_full");
    table.verify_no_collisions().expect("no collisions");

    let names = table.find_by_name("name");
    assert_eq!(names.len(), 1, "must NOT fabricate Dummy::name");
    let name_sym = table.symbol(names[0]).unwrap();
    assert_eq!(name_sym.kind, SemanticSymbolKind::TraitMethod);
    assert_ne!(name_sym.flags & SYM_FLAG_HAS_DEFAULT_BODY, 0);
    assert_eq!(name_sym.flags & SYM_FLAG_DECL_ONLY, 0);
    assert_eq!(owner_name(&table, name_sym), Some("Codec"));

    let decodes = table.find_by_name("decode");
    assert_eq!(decodes.len(), 2);
    let mut saw_trait_decl = false;
    let mut saw_dummy_impl = false;
    for sid in decodes {
        let sym = table.symbol(sid).unwrap();
        if sym.kind == SemanticSymbolKind::TraitMethod {
            saw_trait_decl = true;
            assert_ne!(sym.flags & SYM_FLAG_DECL_ONLY, 0);
            assert_eq!(owner_name(&table, sym), Some("Codec"));
        } else if sym.kind == SemanticSymbolKind::TraitImplMethod {
            saw_dummy_impl = true;
            assert_eq!(owner_name(&table, sym), Some("<Dummy as Codec>"));
        }
    }
    assert!(saw_trait_decl && saw_dummy_impl);

    let dummy_impl_id = table
        .find_by_name("<Dummy as Codec>")
        .into_iter()
        .find(|&id| table.symbol(id).unwrap().kind == SemanticSymbolKind::TraitImpl)
        .expect("TraitImpl <Dummy as Codec> exists");
    let dummy_children: Vec<&str> = table
        .symbols
        .iter()
        .filter(|s| s.owner == Some(dummy_impl_id))
        .map(|s| table.str(s.name))
        .collect();
    assert_eq!(dummy_children, vec!["decode"]);
}

#[test]
fn fixture_6_inherent_and_trait_impl_same_type() {
    let tmp = TempDir::new("f6_inherent_and_trait");
    tmp.write(
        "src/player.rs",
        r#"
pub trait Renderable {
    fn render(&self);
}

pub struct Player;

impl Player {
    pub fn render(&self) {}
    pub fn reset(&self) {}
}

impl Renderable for Player {
    fn render(&self) {}
}
"#,
    );

    let table = build_full(tmp.path(), "f6").expect("build_full");
    table.verify_no_collisions().expect("no collisions");

    let renders = table.find_by_name("render");
    assert_eq!(renders.len(), 3, "trait decl + inherent impl + trait impl");

    let mut inherent_owner = None;
    let mut trait_impl_owner = None;
    for sid in renders {
        let sym = table.symbol(sid).unwrap();
        match sym.kind {
            SemanticSymbolKind::TraitMethod => {
                assert_eq!(owner_name(&table, sym), Some("Renderable"));
            }
            SemanticSymbolKind::ImplMethod => {
                inherent_owner = sym.owner;
                assert_eq!(owner_name(&table, sym), Some("Player"));
            }
            SemanticSymbolKind::TraitImplMethod => {
                trait_impl_owner = sym.owner;
                assert_eq!(owner_name(&table, sym), Some("<Player as Renderable>"));
            }
            other => panic!("unexpected kind: {other:?}"),
        }
    }
    assert!(inherent_owner.is_some());
    assert!(trait_impl_owner.is_some());
    assert_ne!(inherent_owner, trait_impl_owner);

    let resets = table.find_by_name("reset");
    assert_eq!(resets.len(), 1);
    let reset_sym = table.symbol(resets[0]).unwrap();
    assert_eq!(reset_sym.kind, SemanticSymbolKind::ImplMethod);
    assert_eq!(reset_sym.owner, inherent_owner);
}

#[test]
fn fixture_7_creation_order_independence() {
    let dir_a = TempDir::new("f7_order_a");
    let dir_b = TempDir::new("f7_order_b");

    let files = [
        (
            "src/z.rs",
            "pub struct Z;\nimpl Z { pub fn go(&self) {} }\n",
        ),
        ("src/m.rs", "pub struct M;\npub fn helper() {}\n"),
        (
            "src/a.rs",
            "pub struct A;\nimpl A { pub fn go(&self) {} }\n",
        ),
    ];

    for (rel, content) in &files {
        dir_a.write(rel, content);
    }
    for (rel, content) in files.iter().rev() {
        dir_b.write(rel, content);
    }

    let table_a = build_full(dir_a.path(), "order_repo").expect("build_full A");
    let table_b = build_full(dir_b.path(), "order_repo").expect("build_full B");

    table_a.verify_no_collisions().expect("A no collisions");
    table_b.verify_no_collisions().expect("B no collisions");
    assert_eq!(
        table_a, table_b,
        "tables must be identical regardless of creation order"
    );
    assert_eq!(
        encode(&table_a),
        encode(&table_b),
        "encoded bytes must be identical regardless of creation order"
    );
}

#[test]
fn edge_cases_lexer_multiline_nested_and_disambiguator() {
    let tmp = TempDir::new("edge_cases");
    tmp.write(
        "src/edge.rs",
        r##"
/* outer comment /* nested comment with fake brace } and fn ghost() {} */ still comment */
pub struct Foo<'a> {
    pub label: &'a str,
}

pub trait Greeter<'a, T> {
    fn greet(&self, x: &'a T) -> &'static str;
}

impl<'a, T>
    Greeter<'a, T>
    for Foo<'a>
where
    T: Clone,
{
    fn greet(&self, _x: &'a T) -> &'static str {
        let _s = r#"fn fake_in_raw_string() {}"#;
        fn inner_helper() -> u32 { 42 }
        let _c = '}';
        let _v = inner_helper();
        self.label
    }
}

impl<'a> Foo<'a> {
    pub fn first(&self) -> &'a str { self.label }
}

impl<'a> Foo<'a> {
    pub fn second(&self) -> &'a str { self.label }
}
"##,
    );

    let table = build_full(tmp.path(), "edge").expect("build_full");
    table.verify_no_collisions().expect("no collisions");

    assert!(
        table.find_by_name("ghost").is_empty(),
        "nested block comment must be ignored"
    );
    assert!(
        table.find_by_name("fake_in_raw_string").is_empty(),
        "raw string must be ignored"
    );
    assert!(
        table.find_by_name("inner_helper").is_empty(),
        "inner helper fn inside method body must be ignored"
    );

    let foo_impls: Vec<SymbolId> = table
        .find_by_name("Foo")
        .into_iter()
        .filter(|&id| table.symbol(id).unwrap().kind == SemanticSymbolKind::Impl)
        .collect();
    assert_eq!(foo_impls.len(), 2, "two inherent impl Foo blocks expected");
    let d0 = table.symbol(foo_impls[0]).unwrap().disambiguator;
    let d1 = table.symbol(foo_impls[1]).unwrap().disambiguator;
    assert_eq!((d0, d1), (0, 1), "disambiguators must be 0 and 1");

    let greets = table.find_by_name("greet");
    assert_eq!(greets.len(), 2, "trait decl + multi-line trait impl method");
    assert!(greets.iter().any(|&id| {
        let sym = table.symbol(id).unwrap();
        sym.kind == SemanticSymbolKind::TraitImplMethod
            && owner_name(&table, sym) == Some("<Foo as Greeter>")
    }));
    assert!(!table.find_by_name("first").is_empty());
    assert!(!table.find_by_name("second").is_empty());
}

#[test]
fn determinism_10_repetitions() {
    let tmp = TempDir::new("determinism_10x");
    tmp.write("src/lib.rs", "pub mod a;\npub mod b;\npub fn top() {}\n");
    tmp.write(
        "src/a.rs",
        "pub struct Item;\nimpl Item { pub fn run(&self) {} }\n",
    );
    tmp.write(
        "src/b.rs",
        "pub trait Run { fn run(&self); }\npub struct Impl;\nimpl Run for Impl { fn run(&self) {} }\n",
    );

    let first_table = build_full(tmp.path(), "det_repo").expect("run 0");
    first_table
        .verify_no_collisions()
        .expect("run 0 no collisions");
    let first_bytes = encode(&first_table);
    let first_keys = all_canonical_keys(&first_table);

    for i in 1..10 {
        let t = build_full(tmp.path(), "det_repo").expect("build_full");
        assert_eq!(encode(&t), first_bytes, "bytes diverged on repetition {i}");
        assert_eq!(
            all_canonical_keys(&t),
            first_keys,
            "keys diverged on repetition {i}"
        );
    }
}

#[test]
fn codec_roundtrip_schema_incompatibility_and_corruption() {
    let tmp = TempDir::new("codec_test");
    tmp.write(
        "src/lib.rs",
        "pub struct S;\nimpl S { pub fn f(&self) {} }\n",
    );
    let table = build_full(tmp.path(), "codec_repo").expect("build_full");
    let encoded = encode(&table);

    // Roundtrip encode/decode
    let decoded = decode(&encoded).expect("decode valid");
    assert_eq!(decoded, table);

    // Roundtrip save_atomic/load
    let sem_path = tmp.path().join("cache/symbols.sem");
    save_atomic(&table, &sem_path).expect("save_atomic");
    let loaded = load(&sem_path).expect("load");
    assert_eq!(loaded, table);

    // BadMagic
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'X';
    assert!(matches!(decode(&bad_magic), Err(CodecError::BadMagic)));

    // UnsupportedVersion { found: 99, expected: 1 }
    let mut bad_ver = encoded.clone();
    let v_offset = SEM_MAGIC.len();
    bad_ver[v_offset..v_offset + 2].copy_from_slice(&99u16.to_le_bytes());
    assert!(matches!(
        decode(&bad_ver),
        Err(CodecError::UnsupportedVersion {
            found: 99,
            expected: SEM_SCHEMA_VER
        })
    ));

    // Truncated header & body
    assert!(matches!(decode(&[]), Err(CodecError::Truncated)));
    assert!(matches!(decode(&encoded[..4]), Err(CodecError::Truncated)));
    assert!(matches!(
        decode(&encoded[..encoded.len() / 2]),
        Err(CodecError::Truncated)
    ));
    assert!(matches!(
        decode(&encoded[..encoded.len() - 1]),
        Err(CodecError::Truncated)
    ));

    // Hand-crafted corrupt buffers: out-of-bounds string/file/owner IDs
    let make_buf = |file_rel: u32, sym_file: u32, sym_mod: u32, sym_owner: u32, sym_name: u32| {
        let mut buf = Vec::new();
        buf.extend_from_slice(SEM_MAGIC);
        buf.extend_from_slice(&SEM_SCHEMA_VER.to_le_bytes());
        // repo_key
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(b"r");
        // 1 string: "s"
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(b"s");
        // 1 file
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // file_id
        buf.extend_from_slice(&file_rel.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes()); // content_hash
        buf.extend_from_slice(&0u64.to_le_bytes()); // file_len
                                                    // 1 symbol
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // repo_id
        buf.extend_from_slice(&sym_file.to_le_bytes());
        buf.extend_from_slice(&sym_mod.to_le_bytes());
        buf.extend_from_slice(&sym_owner.to_le_bytes());
        buf.extend_from_slice(&sym_name.to_le_bytes());
        buf.push(SemanticSymbolKind::Function as u8);
        buf.extend_from_slice(&1u32.to_le_bytes()); // declaration_start
        buf.extend_from_slice(&0u32.to_le_bytes()); // disambiguator
        buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        buf
    };

    // OOB file rel_path string ID
    assert!(matches!(
        decode(&make_buf(99, 0, 0, u32::MAX, 0)),
        Err(CodecError::CorruptData(_))
    ));
    // OOB symbol file_id
    assert!(matches!(
        decode(&make_buf(0, 77, 0, u32::MAX, 0)),
        Err(CodecError::CorruptData(_))
    ));
    // OOB symbol module_path string ID
    assert!(matches!(
        decode(&make_buf(0, 0, 88, u32::MAX, 0)),
        Err(CodecError::CorruptData(_))
    ));
    // OOB symbol owner ID
    assert!(matches!(
        decode(&make_buf(0, 0, 0, 5, 0)),
        Err(CodecError::CorruptData(_))
    ));
    // OOB symbol name string ID
    assert!(matches!(
        decode(&make_buf(0, 0, 0, u32::MAX, 66)),
        Err(CodecError::CorruptData(_))
    ));

    // Also verify identity table validator catches invalid refs cleanly
    let bad_table = SemanticSymbolTable {
        schema_version: SEM_SCHEMA_VER,
        repo_key: "r".to_string(),
        strings: vec!["s".to_string()],
        files: vec![FileRecord {
            file_id: FileId(0),
            rel_path: StringId(0),
            content_hash: 0,
            file_len: 0,
        }],
        symbols: vec![SymbolIdentity {
            repo_id: RepoId(0),
            file_id: FileId(0),
            module_path: StringId(0),
            owner: Some(SymbolId(9)),
            name: StringId(0),
            kind: SemanticSymbolKind::Function,
            declaration_start: 1,
            disambiguator: 0,
            flags: 0,
        }],
    };
    assert!(bad_table.verify_no_collisions().is_err());
}

#[test]
fn incremental_equals_full_rebuild() {
    let tmp = TempDir::new("inc_vs_full");
    tmp.write(
        "src/keep1.rs",
        "pub struct Keep1;\nimpl Keep1 { pub fn k1(&self) {} }\n",
    );
    tmp.write("src/keep2.rs", "pub fn keep_two() -> u32 { 2 }\n");
    tmp.write("src/change.rs", "pub fn old_fn() {}\n");
    tmp.write("src/delete.rs", "pub fn gone_fn() {}\n");

    let initial = build_full(tmp.path(), "inc_repo").expect("initial build");
    initial
        .verify_no_collisions()
        .expect("initial no collisions");

    // No-op incremental check
    let (noop_table, noop_stats) = update_incremental(tmp.path(), &initial).expect("noop inc");
    assert_eq!(noop_stats.files_reused, 4);
    assert_eq!(noop_stats.files_reparsed, 0);
    assert_eq!(noop_stats.files_removed, 0);
    assert_eq!(noop_table, initial);
    assert_eq!(encode(&noop_table), encode(&initial));

    // Mutate 1, add 1, delete 1, leave 2 unchanged
    tmp.write("src/change.rs", "pub fn new_fn() {}\npub struct Added;\n");
    tmp.write("src/added.rs", "pub trait Fresh { fn run(&self); }\n");
    tmp.remove("src/delete.rs");

    let (inc_table, stats) = update_incremental(tmp.path(), &initial).expect("inc build");
    let full_table = build_full(tmp.path(), "inc_repo").expect("full rebuild");

    assert!(
        stats.files_reused >= 2,
        "expected >= 2 reused, got {}",
        stats.files_reused
    );
    assert_eq!(
        stats.files_reparsed, 2,
        "expected 1 mutated + 1 added = 2 reparsed"
    );
    assert_eq!(stats.files_removed, 1, "expected 1 removed");

    inc_table.verify_no_collisions().expect("inc no collisions");
    full_table
        .verify_no_collisions()
        .expect("full no collisions");
    assert_eq!(
        inc_table, full_table,
        "incremental table must equal full rebuild"
    );
    assert_eq!(
        encode(&inc_table),
        encode(&full_table),
        "incremental encoded bytes must match full rebuild byte-for-byte"
    );
}

#[test]
fn real_repo_zincos_src_zero_collisions() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let t1 = build_full(manifest_dir, "zincos").expect("build_full run 1");
    let t2 = build_full(manifest_dir, "zincos").expect("build_full run 2");

    t1.verify_no_collisions()
        .expect("zincos repo must have zero semantic collisions");
    assert!(!t1.files.is_empty());
    assert!(!t1.symbols.is_empty());
    assert_eq!(t1, t2);
    assert_eq!(encode(&t1), encode(&t2));
}

#[test]
fn audit_g1_hardening_edges() {
    let tmp = TempDir::new("g1_hardening");
    // 1. Escaped single-quote char literal '\'' + Fn() -> R bound inside impl<...>
    // 2. Two duplicate impl Foo blocks on the SAME single line
    tmp.write(
        "src/lib.rs",
        r#"
pub fn quote_char() -> char { '\'' }
pub struct Boxed<T>(T);
impl<T: Fn() -> usize> Boxed<T> {
    pub fn call(&self) -> usize { 0 }
}
pub struct Dup;
impl Dup { pub fn bar(&self) {} } impl Dup { pub fn bar(&self) {} }
"#,
    );

    let table = build_full(tmp.path(), "g1_hard").expect("build_full");
    table
        .verify_no_collisions()
        .expect("single-line duplicate impls & escaped char must have zero collisions");
    assert_eq!(table.find_by_name("quote_char").len(), 1);
    assert_eq!(table.find_by_name("call").len(), 1);
    let bars = table.find_by_name("bar");
    assert_eq!(bars.len(), 2);
    assert_ne!(table.canonical_key(bars[0]), table.canonical_key(bars[1]));

    // 3. Cyclic owner rejection in codec::decode
    let mut bad = table.clone();
    assert!(bad.symbols.len() >= 2);
    bad.symbols[0].owner = Some(SymbolId(1));
    bad.symbols[1].owner = Some(SymbolId(0));
    let bytes = encode(&bad);
    match decode(&bytes) {
        Err(CodecError::CorruptData("cyclic symbol owner")) => {}
        other => panic!("expected CorruptData(cyclic symbol owner), got {:?}", other),
    }
}
