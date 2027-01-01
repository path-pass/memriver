use memriver_core::models::errors::ValueError;
use memriver_test_support::isolated_command;

use super::*;
use crate::mcp::test_store::store;
use crate::protocol_text::{SESSION_PENDING, SESSION_UNIDENTIFIED, UNTRUSTED_DATA_NOTICE};

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn error(reply: ToolReply) -> String {
    match reply {
        ToolReply::Error(text) => text,
        other => panic!("no error: {other:?}"),
    }
}

fn answer(reply: ToolReply) -> Map<String, Value> {
    match reply {
        ToolReply::Object(members) => members,
        other => panic!("no object: {other:?}"),
    }
}

fn header(reply: ToolReply) -> String {
    match reply {
        ToolReply::Text(text) => text.lines().next().unwrap().to_string(),
        other => panic!("no text: {other:?}"),
    }
}

const NINE: [&str; 9] = [
    "memory_index",
    "memory_read",
    "memory_search",
    "memory_write",
    "memory_update",
    "memory_delete",
    "session_search",
    "session_confirm",
    "session_register",
];

#[test]
fn nine_tools_in_order() {
    let names: Vec<&str> = TOOLS
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, NINE);
}

#[test]
fn annotations_match_the_spec() {
    let reads = json!({"readOnlyHint": true});
    let writes = json!({"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false});
    for tool in TOOLS.iter() {
        let wanted = match tool["name"].as_str().unwrap() {
            "memory_index" | "memory_read" | "memory_search" | "session_search" => &reads,
            "memory_delete" => &Value::Null,
            _ => &writes,
        };
        assert_eq!(&tool["annotations"], wanted, "{}", tool["name"]);
    }
}

#[test]
fn delete_has_no_annotation() {
    // a client that asks before an unannotated tool keeps asking before this one
    assert!(!TOOLS[5].as_object().unwrap().contains_key("annotations"));
}

#[test]
fn session_search_ends_with_the_untrusted_data_notice() {
    let description = TOOLS[6]["description"].as_str().unwrap();
    assert!(description.ends_with(UNTRUSTED_DATA_NOTICE));
}

#[test]
fn an_unknown_tool_is_pythons_sentence() {
    let store = store();
    let state = store.state(None);
    for (name, shown) in [
        ("nope", "Unknown tool: 'nope'"),
        ("it's", "Unknown tool: \"it's\""),
        ("a\nb", "Unknown tool: 'a\\nb'"),
        ("", "Unknown tool: ''"),
    ] {
        assert_eq!(error(call(&state, name, &Map::new(), &Map::new())), shown);
    }
}

#[test]
fn session_tools_refuse_in_directory_mode() {
    let store = store();
    for harness in [None, Some(AnyHarness::Cursor), Some(AnyHarness::Kiro)] {
        let state = store.state(harness);
        for name in &NINE[6..] {
            let meta = map(
                json!({"claudecode/toolUseId": "t", "x-codex-turn-metadata": {"session_id": "s"}}),
            );
            assert_eq!(
                error(call(&state, name, &Map::new(), &meta)),
                "session tools are not available for this harness registration"
            );
        }
    }
}

#[test]
fn claude_key_from_call_record_then_env() {
    let store = store();
    store.session(Harness::ClaudeCode, "recorded", &store.work, "startup");
    let sessions = store.services(None).session;
    let recorded = SessionKey::new(Harness::ClaudeCode, "recorded").unwrap();
    sessions
        .record_tool_call(&recorded, "call-1", Some("/from/here"))
        .unwrap();
    let mut env = store.env.clone();
    let key = |meta: Value, env: &Env| {
        session_key(Harness::ClaudeCode, &map(meta), env, &sessions).unwrap()
    };
    let named = |id: &str| {
        (
            Some(SessionKey::new(Harness::ClaudeCode, id).unwrap()),
            None,
        )
    };
    let by_call = (Some(recorded.clone()), Some("/from/here".to_string()));
    let call_1 = json!({"claudecode/toolUseId": "call-1"});
    assert_eq!(key(call_1.clone(), &env), by_call);
    assert_eq!(key(json!({}), &env), (None, None));
    env.insert("CLAUDE_CODE_SESSION_ID".to_string(), "started".to_string());
    assert_eq!(key(call_1, &env), by_call, "the record comes first");
    for meta in [
        json!({}),
        json!({"claudecode/toolUseId": "call-2"}),
        json!({"claudecode/toolUseId": "no id"}),
        json!({"claudecode/toolUseId": 1}),
        // another harness's way to say it
        json!({"x-codex-turn-metadata": {"session_id": "other"}}),
    ] {
        assert_eq!(key(meta, &env), named("started"));
    }
    env.insert("CLAUDE_CODE_SESSION_ID".to_string(), "no id".to_string());
    assert_eq!(key(json!({}), &env), (None, None));
}

#[test]
fn an_error_of_the_call_record_is_an_error_and_the_environment_is_not_asked() {
    let store = store();
    store
        .sql()
        .execute_batch("PRAGMA user_version = 4")
        .unwrap();
    let mut env = store.env.clone();
    env.insert("CLAUDE_CODE_SESSION_ID".to_string(), "started".to_string());
    let meta = map(json!({"claudecode/toolUseId": "call-1"}));
    let key = session_key(
        Harness::ClaudeCode,
        &meta,
        &env,
        &store.services(None).session,
    );
    assert_eq!(key, Err(CoreError::StoreNeedsUpgrade(4)));
}

#[test]
fn a_storage_failure_of_the_call_record_falls_back_to_the_environment() {
    let store = store();
    store.sql().execute_batch("DROP TABLE tool_calls").unwrap();
    let mut env = store.env.clone();
    env.insert("CLAUDE_CODE_SESSION_ID".to_string(), "started".to_string());
    let meta = map(json!({"claudecode/toolUseId": "call-1"}));
    let key = session_key(
        Harness::ClaudeCode,
        &meta,
        &env,
        &store.services(None).session,
    );
    let started = SessionKey::new(Harness::ClaudeCode, "started").unwrap();
    assert_eq!(key, Ok((Some(started), None)));
}

#[test]
fn codex_key_needs_an_object_not_a_string() {
    let store = store();
    let sessions = store.services(None).session;
    let key = |turn: Value| {
        let meta = map(json!({"x-codex-turn-metadata": turn}));
        session_key(Harness::Codex, &meta, &store.env, &sessions).unwrap()
    };
    let named = SessionKey::new(Harness::Codex, "s-1").unwrap();
    assert_eq!(key(json!({"session_id": "s-1"})), (Some(named), None));
    for turn in [
        json!("{\"session_id\": \"s-1\"}"),
        json!([{"session_id": "s-1"}]),
        json!({"session_id": {"session_id": "s-1"}}),
        json!({"session_id": 1}),
        json!({"session_id": "no id"}),
        json!({}),
        Value::Null,
    ] {
        assert_eq!(key(turn.clone()), (None, None), "{turn}");
    }
}

#[test]
fn no_key_is_unidentified_and_reads_global_only() {
    let store = store();
    for harness in [AnyHarness::ClaudeCode, AnyHarness::Codex] {
        let state = store.state(Some(harness));
        let none = Map::new();
        assert!(
            header(call(&state, "memory_index", &none, &none))
                .starts_with("project: none — this session is not registered with memriver")
        );
        let everything = map(json!({"query": "a"}));
        let ToolReply::List(found) = call(&state, "memory_search", &everything, &none) else {
            panic!("a list")
        };
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["collection"], "global");
        let write = map(json!({"content": "c", "type": "project"}));
        assert_eq!(
            error(call(&state, "memory_write", &write, &none)),
            SESSION_UNIDENTIFIED
        );
        for tool in ["session_confirm", "session_register"] {
            assert_eq!(
                error(call(&state, tool, &none, &none)),
                SESSION_UNIDENTIFIED
            );
        }
    }
}

#[test]
fn write_from_pending_names_session_confirm() {
    let store = store();
    store.session(Harness::Codex, "p", &store.work, "resume");
    let state = store.state(Some(AnyHarness::Codex));
    let meta = map(json!({"x-codex-turn-metadata": {"session_id": "p"}}));
    let write = map(json!({"content": "c", "type": "project"}));
    let refused = error(call(&state, "memory_write", &write, &meta));
    assert_eq!(refused, SESSION_PENDING);
    assert!(refused.contains("session_confirm"));
}

#[test]
fn memory_delete_echoes_the_callers_id() {
    let store = store();
    let state = store.state(None);
    let none = Map::new();
    let write = map(json!({"content": "c", "type": "project"}));
    let written = answer(call(&state, "memory_write", &write, &none));
    let delete = json!({"memory_id": written["id"], "expected_version": 1});
    let deleted = answer(call(&state, "memory_delete", &map(delete), &none));
    assert_eq!(deleted, map(json!({"deleted": written["id"]})));
}

#[test]
fn a_hit_shows_sixty_characters_and_an_ellipsis() {
    let store = store();
    let state = store.state(None);
    let none = Map::new();
    for (length, more) in [(60, ""), (61, "…")] {
        let write = map(json!({
            "content": "é".repeat(length), "type": "project", "description": format!("of {length}"),
        }));
        let written = answer(call(&state, "memory_write", &write, &none));
        let search = map(json!({"query": format!("{length}")}));
        let ToolReply::List(found) = call(&state, "memory_search", &search, &none) else {
            panic!("a list")
        };
        assert_eq!(
            found,
            [json!({
                "id": written["id"], "collection": "project", "type": "project",
                "description": format!("of {length}"), "snippet": "é".repeat(60) + more,
            })]
        );
    }
}

/// The test starts itself again, in a directory that holds the file `CHILD`: what a
/// process writes on stderr is seen from outside.
#[test]
fn a_panic_and_an_unexpected_failure_are_one_line_each() {
    const CHILD: &str = "the-child-of-this-test";
    const NAME: &str = "mcp::tools::tests::a_panic_and_an_unexpected_failure_are_one_line_each";
    let id = "mmmmmmmmmm";
    if std::path::Path::new(CHILD).exists() {
        let broken = |tool: &str| {
            answered(tool, Some(id), || {
                Err(WriteError::Value(ValueError::new("MARKER made up")).into())
            })
        };
        assert_eq!(
            error(answered("memory_read", Some(id), || panic!("MARKER {id}"))),
            format!("could not read entry: {id}")
        );
        assert_eq!(error(broken("memory_write")), "MARKER made up");
        assert_eq!(
            error(broken("memory_update")),
            format!("could not update entry: {id}")
        );
        return;
    }
    let store = store();
    std::fs::write(store.sandbox.dir.path().join(CHILD), "").unwrap();
    let output = isolated_command(&store.sandbox, &std::env::current_exe().unwrap())
        .args([NAME, "--exact", "--nocapture"])
        .envs([("RUST_BACKTRACE", "full"), ("RUST_LIB_BACKTRACE", "1")])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}"
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "memory_read failed: panic\nmemory_update failed: value-error\n"
    );
}

fn refused(name: &str, arguments: Value) -> String {
    validate(name, &map(arguments)).unwrap_err()
}

#[test]
fn validate_reports_missing_unexpected_and_wrong_type_without_coercion() {
    // the declared fields first, in the schema's order, then the others in the caller's;
    // each line says all there is to say
    assert_eq!(
        refused(
            "memory_write",
            json!({"zz": 1, "description": null, "sync": "false", "aa": 2, "type": "note"})
        ),
        "invalid arguments for memory_write: content: missing\n\
         invalid arguments for memory_write: type: expected one of user, feedback, project, \
         reference\n\
         invalid arguments for memory_write: sync: expected boolean\n\
         invalid arguments for memory_write: description: expected string\n\
         invalid arguments for memory_write: zz: unexpected\n\
         invalid arguments for memory_write: aa: unexpected"
    );
    for (name, arguments, problem) in [
        (
            "memory_index",
            json!({"tag": 1}),
            "tag: expected string or null",
        ),
        (
            "memory_search",
            json!({"query": "q", "limit": "5"}),
            "limit: expected integer or null",
        ),
        (
            "memory_search",
            json!({"query": "q", "limit": true}),
            "limit: expected integer or null",
        ),
        (
            "memory_search",
            json!({"query": ["q"]}),
            "query: expected string",
        ),
        (
            "memory_read",
            json!({"memory_id": null}),
            "memory_id: expected string",
        ),
        (
            "memory_delete",
            json!({"memory_id": "x", "expected_version": "1"}),
            "expected_version: expected integer",
        ),
        (
            "memory_delete",
            json!({"memory_id": "x", "expected_version": null}),
            "expected_version: expected integer",
        ),
        (
            "memory_write",
            json!({"content": "c", "type": "user", "sync": 1}),
            "sync: expected boolean",
        ),
        ("session_confirm", json!({"x": null}), "x: unexpected"),
    ] {
        assert_eq!(
            refused(name, arguments),
            format!("invalid arguments for {name}: {problem}")
        );
    }
    for (name, arguments) in [
        ("memory_index", json!({})),
        ("memory_index", json!({"tag": null})),
        ("memory_search", json!({"query": "", "limit": null})),
        (
            "memory_write",
            json!({"content": "", "type": "user", "sync": false, "description": ""}),
        ),
        (
            "memory_update",
            json!({"memory_id": "", "expected_version": -1, "content": "",
                                 "description": null}),
        ),
        ("session_search", json!({})),
        ("session_register", json!({})),
    ] {
        assert_eq!(validate(name, &map(arguments)), Ok(()));
    }
}

#[test]
fn validate_repeats_no_value_and_shows_a_name_on_one_line_cut_at_120() {
    const MARKER: &str = "MARKER";
    for arguments in [
        json!({"content": MARKER}),
        json!({"content": "c", "type": MARKER}),
        json!({"content": [MARKER], "type": "user"}),
        json!({"content": {MARKER: MARKER}, "type": "user", "sync": MARKER}),
        json!({"content": "c", "type": "user", "x": MARKER}),
    ] {
        assert!(!refused("memory_write", arguments).contains(MARKER));
    }
    let name = format!("a\nb\u{2028}{}", "é".repeat(200));
    assert_eq!(
        refused("session_confirm", json!({name: 1})),
        format!(
            "invalid arguments for session_confirm: a b {}: unexpected",
            "é".repeat(116)
        )
    );
}

#[test]
fn a_whole_number_inside_64_bits_is_an_integer_however_it_is_written_and_every_other_is_refused() {
    let taken = |token: &str| {
        // as it stands in a line: the parser decides what a token is
        let arguments: Value = serde_json::from_str(&format!("{{\"limit\": {token}}}")).unwrap();
        match &arguments["limit"] {
            Value::Number(number) => whole(number),
            other => panic!("{other}"),
        }
    };
    for (token, number) in [
        ("1.0", 1),
        ("3.0", 3),
        ("1e2", 100),
        ("1E2", 100),
        ("-0.0", 0),
        ("-0", 0),
        ("0.0", 0),
        ("9223372036854775807", i64::MAX),
        ("-9223372036854775808", i64::MIN),
        ("9223372036854774784.0", 9_223_372_036_854_774_784),
        ("-9223372036854774784.0", -9_223_372_036_854_774_784),
        ("9007199254740993.0", 9_007_199_254_740_992),
        ("1000000000000000000.0", 1_000_000_000_000_000_000),
        ("1.0000000000000000001", 1),
    ] {
        assert_eq!(taken(token), Some(number), "{token}");
    }
    for token in [
        "1.5",
        "0.9999999999999999",
        "3.00000000000000025",
        "3.00000000000000024",
        "1e30",
        "-1e30",
        "9223372036854775808",
        "-9223372036854775809",
        "18446744073709551615",
        "18446744073709551616",
        "1000000000000000000000000000000",
        "-1000000000000000000000000000000",
        "9223372036854775807.0",
        "9223372036854775808.0",
        "-9223372036854775808.0",
    ] {
        assert_eq!(taken(token), None, "{token}");
    }
    // these are no JSON numbers here: the line that holds one never becomes a call
    for token in [
        "1e400",
        "-1e400",
        "NaN",
        "Infinity",
        &format!("1{}", "0".repeat(400)),
    ] {
        assert!(serde_json::from_str::<Value>(token).is_err(), "{token}");
    }
}

#[test]
fn a_store_of_an_older_schema_refuses_every_tool_that_asks_it() {
    let store = store();
    store
        .sql()
        .execute_batch("PRAGMA user_version = 4")
        .unwrap();
    for harness in [None, Some(AnyHarness::Codex)] {
        let state = store.state(harness);
        let meta = map(json!({"x-codex-turn-metadata": {"session_id": "s"}}));
        for (name, arguments) in [
            ("memory_index", json!({})),
            ("memory_read", json!({"memory_id": "x"})),
            ("memory_search", json!({"query": "q"})),
            ("memory_write", json!({"content": "c", "type": "user"})),
        ] {
            assert_eq!(
                error(call(&state, name, &map(arguments), &meta)),
                "The memory store is at schema version 4, which this memriver does not \
                 support; no change was made."
            );
        }
    }
}
