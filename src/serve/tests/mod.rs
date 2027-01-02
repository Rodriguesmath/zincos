use super::*;

mod bundle;
mod lifecycle;
mod security;
mod sessions_invalidation;
mod sessions_managed;
mod tools_basic;
mod tools_cache;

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

#[test]
fn catch_panic_turns_handler_panics_into_error_text() {
    let ok = catch_panic(|| 7u8);
    assert_eq!(ok, Ok(7));
    let err = catch_panic(|| -> u8 { panic!("boom in handler") }).unwrap_err();
    assert!(err.contains("internal panic"), "got: {err}");
    assert!(err.contains("boom in handler"), "got: {err}");
}

#[test]
fn panic_response_keeps_the_request_id_so_the_client_does_not_hang() {
    let resp = mcp::panic_response(
        r#"{"jsonrpc":"2.0","id":42,"method":"tools/call"}"#,
        "internal panic: x",
    );
    assert!(resp.contains(r#""id":42"#), "lost request id: {resp}");
    assert!(resp.contains("-32603"), "wrong code: {resp}");
    assert!(resp.contains("internal panic: x"), "wrong message: {resp}");

    // A notification (no id) and unparsable input must not fabricate a response id.
    let resp = mcp::panic_response("not json", "internal panic: y");
    assert!(resp.contains(r#""id":null"#), "got: {resp}");
}
