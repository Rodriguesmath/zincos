use super::*;

#[test]
fn r02_parse_target_spec_preserves_double_colon_and_escaped_colon() {
    let p1 = parse_target_spec("crates/player-engine/src/lib.rs:MpvPlayer::new", None).unwrap();
    assert_eq!(p1.path, "crates/player-engine/src/lib.rs");
    assert_eq!(
        p1.selector,
        TargetSelector::Symbol {
            qualified_symbol: "MpvPlayer::new".into(),
            kind: None,
            occurrence: None,
            line_hint: None,
        }
    );

    let p2 = parse_target_spec(
        "marketplace/src/safety.py:f:ClinicalSafetyGateService.allergen_synonyms@37#2",
        None,
    )
    .unwrap();
    assert_eq!(p2.path, "marketplace/src/safety.py");
    assert_eq!(
        p2.selector,
        TargetSelector::Symbol {
            qualified_symbol: "ClinicalSafetyGateService.allergen_synonyms".into(),
            kind: Some(Kind::Fn),
            occurrence: Some(2),
            line_hint: Some(37),
        }
    );

    let escaped = escape_target_spec("ns:v1/mod:part.rs", "Widget::new#1");
    let p3 = parse_target_spec(&escaped, None).unwrap();
    assert_eq!(p3.path, "ns:v1/mod:part.rs");
    assert_eq!(
        p3.selector,
        TargetSelector::Symbol {
            qualified_symbol: "Widget::new".into(),
            kind: None,
            occurrence: Some(1),
            line_hint: None,
        }
    );

    let p_range = parse_target_spec("src/a.rs:10-25", None).unwrap();
    assert_eq!(p_range.selector, TargetSelector::LineRange(10, 25));

    let p_line = parse_target_spec("src/a.rs:42", None).unwrap();
    assert_eq!(p_line.selector, TargetSelector::Line(42));

    assert!(parse_target_spec("src/a.rs:foo#0", None).is_err());
    assert!(parse_target_spec("src/a.rs:foo@0", None).is_err());
}

#[test]
fn r02_r03_rust_qualified_lifetimes_and_ambiguous_homonyms() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!("zincos_r02_rs_{}_{}", std::process::id(), nanos));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let rs = tmp.join("player.rs");
    fs::write(
        &rs,
        "pub struct StartGuard<'a> { s: &'a str }\n\
         impl Drop for StartGuard<'_> {\n\
             fn drop(&mut self) {\n\
                 let _ = self.s;\n\
             }\n\
         }\n\
         pub struct Alpha;\n\
         impl Alpha {\n\
             pub fn new() -> Self { Self }\n\
         }\n\
         pub struct MpvPlayer;\n\
         impl MpvPlayer {\n\
             pub fn new() -> Self { Self }\n\
         }\n\
         impl Drop for MpvPlayer {\n\
             fn drop(&mut self) {\n\
                 let _ = 1;\n\
             }\n\
         }\n",
    )
    .unwrap();
    let idx = tmp.join("nope");

    // 1. Qualified Rust symbols resolve cleanly (including after lifetime `'_`)
    let mpv_new = cmd_extract(
        &format!("{}:MpvPlayer::new", rs.display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        mpv_new.contains("#13-13 (MpvPlayer::new)"),
        "got:\n{mpv_new}"
    );
    let sg_drop = cmd_extract(
        &format!("{}:StartGuard::drop", rs.display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        sg_drop.contains("#3-5 (StartGuard::drop)"),
        "got:\n{sg_drop}"
    );
    let mpv_drop = cmd_extract(
        &format!("{}:MpvPlayer::drop", rs.display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        mpv_drop.contains("#16-18 (MpvPlayer::drop)"),
        "got:\n{mpv_drop}"
    );

    // 2. Unqualified ambiguous `new` NEVER picks first silently; lists deterministic candidates
    let err_new =
        cmd_extract(&format!("{}:new", rs.display()), &idx, false, None, None).unwrap_err();
    assert!(
        err_new.contains("ambiguous symbol 'new'"),
        "got:\n{err_new}"
    );
    assert!(
        err_new.contains("#1") && err_new.contains("Alpha::new"),
        "got:\n{err_new}"
    );
    assert!(
        err_new.contains("#2") && err_new.contains("MpvPlayer::new"),
        "got:\n{err_new}"
    );
    assert!(err_new.find("Alpha::new").unwrap() < err_new.find("MpvPlayer::new").unwrap());

    // 3. Ambiguous `drop` lists both StartGuard::drop and MpvPlayer::drop
    let err_drop =
        cmd_extract(&format!("{}:drop", rs.display()), &idx, false, None, None).unwrap_err();
    assert!(
        err_drop.contains("StartGuard::drop") && err_drop.contains("MpvPlayer::drop"),
        "got:\n{err_drop}"
    );

    // 4. Disambiguation via #occurrence, @line, and :line
    let occ2 = cmd_extract(&format!("{}:new#2", rs.display()), &idx, false, None, None).unwrap();
    assert!(occ2.contains("#13-13 (MpvPlayer::new)"), "got:\n{occ2}");
    let at9 = cmd_extract(&format!("{}:new@9", rs.display()), &idx, false, None, None).unwrap();
    assert!(at9.contains("#9-9 (Alpha::new)"), "got:\n{at9}");
    let line13 = cmd_extract(&format!("{}:13", rs.display()), &idx, false, None, None).unwrap();
    assert!(line13.contains("pub fn new() -> Self"), "got:\n{line13}");

    // 5. Out-of-range occurrence reports candidates explicitly
    let err_oob =
        cmd_extract(&format!("{}:new#3", rs.display()), &idx, false, None, None).unwrap_err();
    assert!(
        err_oob.contains("occurrence #3 out of range"),
        "got:\n{err_oob}"
    );

    // 6. cmd_anchor shares the same qualified & ambiguity semantics
    let anch_ok = crate::intel::cmd_anchor(&format!("{}:MpvPlayer::drop", rs.display())).unwrap();
    assert!(
        anch_ok.contains("impl Drop for MpvPlayer") && anch_ok.contains("[unique:"),
        "got:\n{anch_ok}"
    );
    let anch_amb = crate::intel::cmd_anchor(&format!("{}:drop", rs.display())).unwrap_err();
    assert!(
        anch_amb.contains("ambiguous symbol 'drop'"),
        "got:\n{anch_amb}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn r02_r03_python_qualified_property_setter_and_kind_disambiguation() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!("zincos_r02_py_{}_{}", std::process::id(), nanos));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let py = tmp.join("safety.py");
    fs::write(
        &py,
        concat!(
            "class ClinicalSafetyGateService:\n",
            "    @property\n",
            "    def allergen_synonyms(self):\n",
            "        return self._synonyms\n",
            "\n",
            "    @allergen_synonyms.setter\n",
            "    def allergen_synonyms(self, value):\n",
            "        self._synonyms = value\n",
            "\n",
            "    def audit(self, offer):\n",
            "        return offer\n",
            "\n",
            "class Other:\n",
            "    def audit(self):\n",
            "        return None\n",
        ),
    )
    .unwrap();
    let idx = tmp.join("nope");

    // 1. Unique qualified Python method resolves cleanly even when method name is duplicated across classes
    let audit_ok = cmd_extract(
        &format!("{}:ClinicalSafetyGateService.audit", py.display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        audit_ok.contains("#10-11 (ClinicalSafetyGateService.audit)"),
        "got:\n{audit_ok}"
    );

    // 2. Property + setter with same qualified name returns explicit ambiguity with decorator hints
    let err_prop = cmd_extract(
        &format!(
            "{}:ClinicalSafetyGateService.allergen_synonyms",
            py.display()
        ),
        &idx,
        false,
        None,
        None,
    )
    .unwrap_err();
    assert!(err_prop.contains("ambiguous symbol"), "got:\n{err_prop}");
    assert!(
        err_prop.contains("[@property]") && err_prop.contains("[@allergen_synonyms.setter]"),
        "got:\n{err_prop}"
    );

    // 3. Disambiguate property vs setter via #1/#2 and @line
    let getter = cmd_extract(
        &format!(
            "{}:ClinicalSafetyGateService.allergen_synonyms#1",
            py.display()
        ),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(getter.contains("return self._synonyms"), "got:\n{getter}");
    let setter = cmd_extract(
        &format!(
            "{}:ClinicalSafetyGateService.allergen_synonyms@7",
            py.display()
        ),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(setter.contains("self._synonyms = value"), "got:\n{setter}");

    // 4. Kind disambiguation when same name exists with different kinds (e.g. Rust mod vs fn)
    let rs_kind = tmp.join("kinds.rs");
    fs::write(
        &rs_kind,
        "pub struct Token { id: u32 }\n\
         pub fn Token() -> u32 { 1 }\n",
    )
    .unwrap();
    let err_kind = cmd_extract(
        &format!("{}:Token", rs_kind.display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap_err();
    assert!(
        err_kind.contains("ambiguous symbol 'Token'"),
        "got:\n{err_kind}"
    );
    let only_fn = cmd_extract(
        &format!("{}:f:Token", rs_kind.display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(only_fn.contains("pub fn Token()"), "got:\n{only_fn}");
    let only_cls = cmd_extract(
        &format!("{}:c:Token", rs_kind.display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(only_cls.contains("pub struct Token"), "got:\n{only_cls}");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn r02_r03_homonymous_files_and_colon_literal_paths() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp =
        std::env::temp_dir().join(format!("zincos_r02_files_{}_{}", std::process::id(), nanos));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("a")).unwrap();
    fs::create_dir_all(tmp.join("b")).unwrap();
    fs::write(
        tmp.join("a/utils.py"),
        "def helper():\n    return 'from_a'\n",
    )
    .unwrap();
    fs::write(
        tmp.join("b/utils.py"),
        "def helper():\n    return 'from_b'\n",
    )
    .unwrap();
    let idx = tmp.join("nope");

    // Homonymous files resolve strictly by explicit path; bare filename does not silently pick one
    let from_a = cmd_extract(
        &format!("{}:helper", tmp.join("a/utils.py").display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    let from_b = cmd_extract(
        &format!("{}:helper", tmp.join("b/utils.py").display()),
        &idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(from_a.contains("from_a") && !from_a.contains("from_b"));
    assert!(from_b.contains("from_b") && !from_b.contains("from_a"));
    assert!(cmd_extract(
        &format!("{}:helper", tmp.join("utils.py").display()),
        &idx,
        false,
        None,
        None
    )
    .is_err());

    #[cfg(unix)]
    {
        fs::create_dir_all(tmp.join("ns:v1")).unwrap();
        let colon_file = tmp.join("ns:v1/mod:part.rs");
        fs::write(
            &colon_file,
            "pub struct Boxed;\nimpl Boxed {\n    pub fn run() -> u32 { 77 }\n}\n",
        )
        .unwrap();
        // Both escaped `\:` and filesystem-aware unescaped colon path resolve `Boxed::run`
        let esc = escape_target_spec(&colon_file.to_string_lossy(), "Boxed::run");
        let ex_esc = cmd_extract(&esc, &idx, false, None, None).unwrap();
        assert!(ex_esc.contains("77"), "got:\n{ex_esc}");

        let unesc = format!("{}:Boxed::run", colon_file.display());
        let ex_unesc = cmd_extract(&unesc, &idx, false, None, None).unwrap();
        assert!(ex_unesc.contains("77"), "got:\n{ex_unesc}");
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn r04_c_typedef_struct_prototypes_macros_and_index_ranges() {
    let p = Path::new("tests/fixtures/reliability/c_ranges.h");
    let raw = fs::read_to_string(p).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    let idx = Path::new("nope");

    // 1. Indexer (`scan_dir_with_inv`) records declaration_start (the `typedef` line), NOT the closing `}` line
    let tmp = std::env::temp_dir().join(format!("zincos_r04_idx_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    fs::write(tmp.join("c_ranges.h"), &raw).unwrap();
    let g = crate::scan::scan_dir_with_inv(&tmp, None);
    let node_line = |name: &str| g.nodes.iter().find(|n| n.name == name).map(|n| n.line);
    assert_eq!(node_line("anon_struct_t"), Some(7));
    assert_eq!(node_line("named_struct_t"), Some(13));
    assert_eq!(node_line("status_enum_t"), Some(25));
    assert_eq!(node_line("allman_union_t"), Some(31));
    assert_eq!(node_line("simple_u32_t"), Some(39));
    assert_eq!(node_line("fp_cb_t"), Some(40));
    assert_eq!(node_line("proto_one"), Some(43));
    assert_eq!(node_line("proto_multi"), Some(48));

    // 2. cmd_sig reports declaration_start for typedefs
    let sig = cmd_sig_opts(p, false).unwrap();
    assert!(sig.contains("L7:t: typedef anon_struct_t"), "got:\n{sig}");
    assert!(sig.contains("L13:t: typedef named_struct_t"), "got:\n{sig}");
    assert!(sig.contains("L25:t: typedef status_enum_t"), "got:\n{sig}");
    assert!(sig.contains("L31:t: typedef allman_union_t"), "got:\n{sig}");

    // 3. SymbolSpan exact ranges (declaration_start, name_line, body_start/end, declaration_end)
    let s_anon = compute_symbol_span(&lines, Some(Lang::C), 7);
    assert_eq!(
        (
            s_anon.declaration_start,
            s_anon.name_line,
            s_anon.body_start,
            s_anon.body_end,
            s_anon.declaration_end
        ),
        (7, 10, Some(7), Some(10), 10)
    );

    // Legacy closing-line pointer (L10) rewinds cleanly to L7..=L10
    let s_legacy = compute_symbol_span(&lines, Some(Lang::C), 10);
    assert_eq!(
        (
            s_legacy.declaration_start,
            s_legacy.name_line,
            s_legacy.declaration_end
        ),
        (7, 10, 10)
    );

    // Nested braces + comment `}` inside named typedef struct
    let s_named = compute_symbol_span(&lines, Some(Lang::C), 13);
    assert_eq!(
        (
            s_named.declaration_start,
            s_named.name_line,
            s_named.declaration_end
        ),
        (13, 22, 22)
    );

    // Allman brace + alias on line after `}`
    let s_allman = compute_symbol_span(&lines, Some(Lang::C), 31);
    assert_eq!(
        (
            s_allman.declaration_start,
            s_allman.name_line,
            s_allman.body_start,
            s_allman.body_end,
            s_allman.declaration_end
        ),
        (31, 36, Some(32), Some(35), 36)
    );

    // Prototypes have NO body and NEVER pull neighbor comments/declarations
    let s_p1 = compute_symbol_span(&lines, Some(Lang::C), 43);
    assert_eq!(
        (
            s_p1.declaration_start,
            s_p1.body_start,
            s_p1.body_end,
            s_p1.declaration_end
        ),
        (43, None, None, 43)
    );

    let s_pm = compute_symbol_span(&lines, Some(Lang::C), 48);
    assert_eq!(
        (
            s_pm.declaration_start,
            s_pm.body_start,
            s_pm.body_end,
            s_pm.declaration_end
        ),
        (48, None, None, 51)
    );

    // Multiline macro stops right after last continuation
    let s_mac = compute_symbol_span(&lines, Some(Lang::C), 54);
    assert_eq!(
        (
            s_mac.declaration_start,
            s_mac.body_start,
            s_mac.declaration_end
        ),
        (54, None, 55)
    );

    // Function with `}` inside string literal & comment closes at true `}`
    let s_fn = compute_symbol_span(&lines, Some(Lang::C), 58);
    assert_eq!(
        (
            s_fn.declaration_start,
            s_fn.body_start,
            s_fn.body_end,
            s_fn.declaration_end
        ),
        (58, Some(58), Some(62), 62)
    );

    // 4. End-to-end cmd_extract checks
    let ex_anon = cmd_extract(
        &format!("{}:anon_struct_t", p.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_anon.contains("#7-10 (anon_struct_t)")
            && ex_anon.contains("dig_T1")
            && ex_anon.contains("} anon_struct_t;"),
        "got:\n{ex_anon}"
    );

    let ex_p1 = cmd_extract(
        &format!("{}:proto_one", p.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_p1.contains("#43-43 (proto_one)")
            && !ex_p1.contains("Neighbor doc comment")
            && !ex_p1.contains("proto_multi"),
        "got:\n{ex_p1}"
    );

    let ex_pm = cmd_extract(
        &format!("{}:proto_multi", p.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_pm.contains("#48-51 (proto_multi)") && !ex_pm.contains("MULTI_MACRO"),
        "got:\n{ex_pm}"
    );

    let ex_fn = cmd_extract(
        &format!("{}:helper_fn", p.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_fn.contains("#58-62 (helper_fn)") && ex_fn.contains("return x + 1;"),
        "got:\n{ex_fn}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn r05_python_multiline_decorators_async_nested_oneline_and_truncation() {
    let p = Path::new("tests/fixtures/reliability/py_ranges.py");
    let raw = fs::read_to_string(p).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    let idx = Path::new("nope");

    // 1. Multiline def includes full signature + full body, excludes neighbor comment
    let s_ml = compute_symbol_span(&lines, Some(Lang::Py), 13);
    assert_eq!(
        (
            s_ml.declaration_start,
            s_ml.name_line,
            s_ml.body_start,
            s_ml.body_end,
            s_ml.declaration_end
        ),
        (13, 13, Some(19), Some(23), 23)
    );
    let ex_ml = cmd_extract(
        &format!("{}:RangeService.set_db_allergen_synonyms", p.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_ml.contains("#13-23")
            && ex_ml.contains("self._synonyms.update(normalized)")
            && !ex_ml.contains("Neighbor comment"),
        "got:\n{ex_ml}"
    );

    // 2. --slice on multiline def captures body assignments too
    let ex_sl = cmd_extract(
        &format!("{}:RangeService.set_db_allergen_synonyms", p.display()),
        idx,
        false,
        Some("synonyms"),
        None,
    )
    .unwrap();
    assert!(
        ex_sl.contains("normalized =") && ex_sl.contains("self._synonyms = normalized"),
        "got:\n{ex_sl}"
    );

    // 3. Multiline decorator + async def + triple-quoted docstring with col-0 line
    let s_async = compute_symbol_span(&lines, Some(Lang::Py), 30);
    assert_eq!(
        (
            s_async.declaration_start,
            s_async.name_line,
            s_async.body_start,
            s_async.body_end,
            s_async.declaration_end
        ),
        (26, 30, Some(34), Some(38), 38)
    );
    let ex_async = cmd_extract(
        &format!("{}:RangeService.fetch_remote", p.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_async.contains("#26-38")
            && ex_async.contains("@decorator_with_args(")
            && ex_async.contains("return data"),
        "got:\n{ex_async}"
    );

    // 4. Property decorator included in declaration_start
    let s_prop = compute_symbol_span(&lines, Some(Lang::Py), 6);
    assert_eq!(
        (
            s_prop.declaration_start,
            s_prop.name_line,
            s_prop.declaration_end
        ),
        (5, 6, 7)
    );

    // 5. Nested def included inside outer_fn; inner_fn extractable directly
    let s_outer = compute_symbol_span(&lines, Some(Lang::Py), 40);
    assert_eq!(
        (s_outer.declaration_start, s_outer.declaration_end),
        (40, 44)
    );
    let s_inner = compute_symbol_span(&lines, Some(Lang::Py), 41);
    assert_eq!(
        (s_inner.declaration_start, s_inner.declaration_end),
        (41, 42)
    );

    // 6. One-line def stops on same line without leaking neighbor comment or next def
    let s_one = compute_symbol_span(&lines, Some(Lang::Py), 47);
    assert_eq!(
        (
            s_one.declaration_start,
            s_one.body_start,
            s_one.body_end,
            s_one.declaration_end
        ),
        (47, Some(47), Some(47), 47)
    );
    let ex_one = cmd_extract(
        &format!("{}:one_liner", p.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_one.contains("#47-47 (one_liner)")
            && !ex_one.contains("Neighbor comment")
            && !ex_one.contains("after_one_liner"),
        "got:\n{ex_one}"
    );

    // 7. Explicit truncation marker when symbol exceeds MAX_EXTRACT_LINES (120L)
    let tmp = std::env::temp_dir().join(format!("zincos_r05_trunc_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let big_py = tmp.join("big.py");
    let mut src = String::from("def very_long(\n    x: int,\n) -> int:\n");
    for i in 0..140 {
        src.push_str(&format!("    x += {i}\n"));
    }
    src.push_str("    return x\n");
    fs::write(&big_py, &src).unwrap();
    let ex_big = cmd_extract(
        &format!("{}:very_long", big_py.display()),
        idx,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_big.contains("[truncated]"),
        "missing [truncated] tag:\n{ex_big}"
    );
    assert!(
        ex_big.contains("...[truncated at 120L; full L1-L144]"),
        "missing explicit truncation footer:\n{ex_big}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn ts_sig_preserves_string_unions_and_separates_adjacent_consts() {
    let tmp = std::env::temp_dir().join(format!("zincos_ts_sig_fix_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let ts = tmp.join("api.ts");
    fs::write(
        &ts,
        "export type DocStatus = 'pending' | 'processing' | 'failed'\n\
         export const InvalidApiKeyError = 'Invalid API Key'\n\
         export const RequireApiKeyError = 'API Key required'\n\
         export const fetchItems = async (\n\
           limit: number,\n\
         ): Promise<string[]> => {\n\
           return []\n\
         }\n",
    )
    .unwrap();
    let out = cmd_sig(&ts).unwrap();
    assert!(
        out.contains("export type DocStatus = 'pending' | 'processing' | 'failed'"),
        "union literals should be preserved:\n{out}"
    );
    assert!(
        out.contains("L2:v: export const InvalidApiKeyError = 'Invalid API Key'\n"),
        "adjacent consts should not merge:\n{out}"
    );
    assert!(
        out.contains("L3:v: export const RequireApiKeyError = 'API Key required'\n"),
        "second const should be separate:\n{out}"
    );
    assert!(
        out.contains(
            "L4-8:v: export const fetchItems = async ( limit: number, ): Promise<string[]> =>"
        ) || out.contains(
            "L4-8:f: export const fetchItems = async ( limit: number, ): Promise<string[]> =>"
        ),
        "multiline arrow fn should still join:\n{out}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn hint_filter_preserves_enclosing_guards_and_slice_tracks_destructuring() {
    let block = vec![
        (
            1,
            "fn resolve(a: Option<i32>, b: Option<i32>) -> i32 {".to_string(),
        ),
        (2, "    let noise = 1;".to_string()),
        (3, "    if let Some(x) = a {".to_string()),
        (4, "        return x;".to_string()),
        (5, "    }".to_string()),
        (6, "    if let Some(y) = b {".to_string()),
        (7, "        return y;".to_string()),
        (8, "    }".to_string()),
        (9, "    0".to_string()),
        (10, "}".to_string()),
    ];
    let filtered = hint_filter_lines(block, "unrelated_token");
    let lines: Vec<usize> = filtered.iter().map(|(ln, _)| *ln).collect();
    assert!(
        lines.contains(&3) && lines.contains(&4),
        "missing if guard for L4: {filtered:?}"
    );
    assert!(
        lines.contains(&6) && lines.contains(&7),
        "missing if guard for L7: {filtered:?}"
    );

    let slice_blk = vec![
        (
            10,
            "pub fn check(&mut self, progress: (u64, u64, bool)) -> bool {",
        ),
        (11, "    let (revision, frames, expected) = progress;"),
        (12, "    if self.revision != revision {"),
        (13, "        self.frames = frames;"),
        (14, "    }"),
        (15, "    let unrelated = 42;"),
        (16, "    expected"),
        (17, "}"),
    ];
    let sliced = slice_lines(&slice_blk, "progress");
    let sl_nums: Vec<usize> = sliced.iter().map(|(ln, _)| *ln).collect();
    assert!(
        sl_nums.contains(&11)
            && sl_nums.contains(&12)
            && sl_nums.contains(&13)
            && sl_nums.contains(&16),
        "got: {sliced:?}"
    );
    assert!(
        !sl_nums.contains(&15),
        "unrelated line should be excluded: {sliced:?}"
    );

    // Monotonic sig order when fitting budget
    let sig = "a.rs 50L [sig]\nL10:f: fn a()\nL30:f: fn b()\n";
    assert_eq!(reorder_sig_by_targets(sig, &[30], 500), sig);
    let trunc = reorder_sig_by_targets(sig, &[30], 10);
    assert!(trunc.contains("-- other signatures --"), "got:\n{trunc}");

    // Slice preserves enclosing guard around return AND 1-hop backward RHS dependency (`var2`)
    let c_blk = vec![
        (1, "int comp(Dev *dev, int raw) {"),
        (2, "    if (!dev) {"),
        (3, "        return 0;"),
        (4, "    }"),
        (5, "    int var1 = raw * 2;"),
        (6, "    int var2 = raw + 1;"),
        (7, "    dev->t_fine = var1 + var2;"),
        (8, "    return dev->t_fine;"),
        (9, "}"),
    ];
    let c_sliced = slice_lines(&c_blk, "var1");
    let c_nums: Vec<usize> = c_sliced.iter().map(|(ln, _)| *ln).collect();
    assert!(
        c_nums.contains(&2) && c_nums.contains(&3),
        "missing if guard for return 0: {c_sliced:?}"
    );
    assert!(
        c_nums.contains(&6),
        "missing backward dep var2: {c_sliced:?}"
    );

    // `--lean --hint` on long class scans past 120 raw lines and preserves enclosing `def`
    let tmp = std::env::temp_dir().join(format!("zincos_hint_long_cls_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let py = tmp.join("big_cls.py");
    let mut src = String::from("class BigStorage:\n    def helper(self):\n");
    for i in 0..140 {
        src.push_str(&format!("        x = {i}\n"));
    }
    src.push_str("    def run_all(self):\n        return self.pipeline.execute()\n");
    fs::write(&py, &src).unwrap();
    let ex = cmd_extract(
        &format!("{}:BigStorage", py.display()),
        Path::new("nope"),
        true,
        None,
        Some("pipeline"),
    )
    .unwrap();
    assert!(
        ex.contains("self.pipeline.execute()"),
        "missed hint match past L120:\n{ex}"
    );
    assert!(
        ex.contains("def run_all(self):"),
        "missed enclosing method def:\n{ex}"
    );

    // TSX inline object props & multi-line discriminated union sig
    let tsx = tmp.join("Comp.tsx");
    fs::write(
        &tsx,
        "type Estado =\n\
           | { tipo: 'carregando' }\n\
           | { tipo: 'recusa'; frase: string }\n\
           | { tipo: 'resumo' }\n\
         \n\
         export function Busca(props: {\n\
           titulo: string\n\
           /** doc comment */\n\
           aoMudar: (x: string) => void\n\
         }) {\n\
           return null\n\
         }\n",
    )
    .unwrap();
    let tsx_sig = cmd_sig(&tsx).unwrap();
    assert!(
        tsx_sig.contains("type Estado = | { tipo: 'carregando' } | { tipo: 'recusa'; frase: string } | { tipo: 'resumo' }"),
        "multiline union mangled:\n{tsx_sig}"
    );
    assert!(
        tsx_sig.contains(
            "export function Busca(props: { titulo: string aoMudar: (x: string) => void })"
        ),
        "inline props truncated:\n{tsx_sig}"
    );

    // Non-lean extract stays 100% verbatim on consecutive duplicate lines (safe for edit_file);
    // --lean keeps [xN] run-length deduplication.
    let dup = tmp.join("dup.rs");
    fs::write(
        &dup,
        "fn repeated() {\n    call(\n        &repo,\n        &repo,\n    );\n}\n",
    )
    .unwrap();
    let verbatim = cmd_extract(
        &format!("{}:repeated", dup.display()),
        Path::new("nope"),
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        verbatim.contains("3|        &repo,\n4|        &repo,\n"),
        "non-lean extract collapsed duplicate lines:\n{verbatim}"
    );
    assert!(
        !verbatim.contains("[x2]"),
        "unexpected [x2] in verbatim extract:\n{verbatim}"
    );

    let lean_dup = cmd_extract(
        &format!("{}:repeated", dup.display()),
        Path::new("nope"),
        true,
        None,
        None,
    )
    .unwrap();
    assert!(
        lean_dup.contains("[x2]"),
        "lean extract should preserve [x2] deduplication:\n{lean_dup}"
    );

    // CLI target validator blocks .env secrets
    assert!(validate_cli_file_path(&tmp, Path::new(".env")).is_err());
    assert!(validate_cli_file_path(&tmp, Path::new("private.pem")).is_err());
    let _ = fs::remove_dir_all(&tmp);
}

/// A miss must teach: the file's own definitions come back with the error, and the near
/// ones first, so a typo costs no extra `sig` turn.
#[test]
fn a_symbol_miss_names_what_the_file_does_define() {
    let dir = std::env::temp_dir().join(format!("zincos_miss_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("m.py");
    let raw =
        "def alpha():\n    pass\n\n\ndef alphabet_size():\n    pass\n\n\nclass Beta:\n    pass\n";
    std::fs::write(&f, raw).unwrap();
    let miss = |q: &str| {
        crate::tools::spec::resolve_file_symbol(&f, raw, q, None, None, None)
            .expect_err("no symbol matches")
    };

    let err = miss("alphab");
    assert!(err.contains("3 defined"), "{err}");
    assert!(err.contains("closest: alphabet_size:"), "{err}");
    // A query with nothing in common degrades to the count plus the next call.
    let err = miss("zzz");
    assert!(
        err.contains("3 defined") && err.contains("zincos sig"),
        "{err}"
    );
    // An exact name is still exact -- the hint must not shadow a real hit.
    assert!(crate::tools::spec::resolve_file_symbol(&f, raw, "Beta", None, None, None).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The tag in `path#a-b (tag)` holds a symbol name on every other path, so a line address
/// printed `(510)` -- a symbol called 510. Name the owner, and when nothing owns the line
/// say so; an out-of-range line must state the file's length instead of asking for a retry.
#[test]
fn a_line_address_names_the_definition_that_owns_it() {
    let dir = std::env::temp_dir().join(format!("zincos_line_label_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("m.py");
    let raw = "x = 1\n\n\ndef alpha():\n    a = 1\n    return a\n\n\ndef beta():\n    return 2\n";
    std::fs::write(&f, raw).unwrap();
    let idx = dir.join("nope");

    let inside = crate::tools::cmd_extract(&format!("{}:5", f.display()), &idx, false, None, None)
        .expect("line 5 is inside alpha");
    assert!(inside.contains("(alpha)"), "got:\n{inside}");
    assert!(inside.contains("inside f:alpha"), "got:\n{inside}");

    let top = crate::tools::cmd_extract(&format!("{}:1", f.display()), &idx, false, None, None)
        .expect("line 1 is module level");
    assert!(top.contains("(top-level)"), "got:\n{top}");

    let past = crate::tools::cmd_extract(&format!("{}:999", f.display()), &idx, false, None, None)
        .expect_err("line 999 does not exist");
    assert!(past.contains("file has 10 lines"), "got:\n{past}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// In Rust the doc block lives above the item, outside the definition, so a slice that
/// started at the `fn` line could show a 90-line function and none of the one paragraph
/// that says what it is for. Contiguity is what decides: a blank line detaches a comment.
#[test]
fn a_rust_slice_starts_at_the_doc_block_attached_to_it() {
    let raw = "fn pad() {}\n\n/// Attached docs.\n/// Second line.\n#[inline]\npub fn documented() {\n    let _ = 1;\n}\n\n// A plain comment, not a doc.\nfn after() {}\n";
    let lines: Vec<&str> = raw.lines().collect();

    let doc = compute_symbol_span(&lines, Some(Lang::Rs), 6);
    assert_eq!(
        (doc.declaration_start, doc.name_line),
        (3, 6),
        "got:{doc:?}"
    );

    let plain = compute_symbol_span(&lines, Some(Lang::Rs), 11);
    assert_eq!(plain.declaration_start, 11, "got:{plain:?}");

    let _ = crate::tools::cmd_extract;
}

/// A pruned slice with almost nothing left in it is a stub: the caller sees the signature and
/// a gap where the answer was, then spends a second call. When the whole block still fits the
/// answer, the full body is the cheaper of the two.
#[test]
fn a_hint_that_matches_almost_nothing_returns_the_whole_block() {
    let mut block = vec![(
        100,
        "pub fn blend_stage2(fused: &mut FxHashMap<&str, f32>) -> f32 {".to_string(),
    )];
    for i in 0..24 {
        block.push((101 + i, format!("    let channel_{i} = 0.0f32;")));
    }
    block.push((125, "}".to_string()));
    let filtered = hint_filter_lines(block.clone(), "blend");
    assert_eq!(
        filtered.len(),
        block.len(),
        "a two-match hint on a 26-line block must not stub it: {filtered:?}"
    );

    // Past the answer cap the pruned view is the only one that reaches the match, so it stays.
    let mut long = vec![(1, "class BigStorage:".to_string())];
    for i in 0..139 {
        long.push((2 + i, format!("    x = {i}")));
    }
    long.push((141, "    def run_all(self):".to_string()));
    let pruned = hint_filter_lines(long, "run_all");
    assert!(
        pruned.len() < 20,
        "a 141-line block must still be pruned: {pruned:?}"
    );
    assert!(
        pruned.iter().any(|(ln, _)| *ln == 141),
        "the matching line must survive: {pruned:?}"
    );

    // An unrelated hint on a short block is also a stub: nothing matched, nothing to prune.
    let small = vec![
        (1, "fn alpha() {".to_string()),
        (2, "    let x = 1;".to_string()),
        (3, "    let y = 2;".to_string()),
        (4, "}".to_string()),
    ];
    assert_eq!(
        hint_filter_lines(small.clone(), "unrelated").len(),
        small.len()
    );
}
