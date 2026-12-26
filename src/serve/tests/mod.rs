use super::*;

mod bundle;
mod tools_basic;
mod tools_cache;
mod sessions_managed;
mod sessions_invalidation;
mod lifecycle;
mod security;

pub(super) fn fresh_canon_dir(p: PathBuf) -> PathBuf {
    let _ = fs::remove_dir_all(&p);
    let _ = fs::create_dir_all(&p);
    crate::security::canonicalize_clean(&p).unwrap_or(p)
}

pub(super) fn jpath(p: &std::path::Path) -> String {
    crate::json::escape_str(&p.to_string_lossy())
}

pub(super) fn parse_envelope_from_mcp(resp: &str) -> crate::json::Value {
    let top = crate::json::parse(resp).expect("valid mcp json");
    let res = top.get("result").expect("result field");
    assert_eq!(
        res.get("isError").and_then(|v| v.as_bool()),
        Some(false),
        "expected isError=false in {resp}"
    );
    let crate::json::Value::Arr(content) = res.get("content").expect("content array") else {
        panic!("expected content array");
    };
    let text = content[0]
        .get("text")
        .and_then(|v| v.as_str())
        .expect("text str");
    crate::json::parse(text).expect("valid envelope json")
}

