//! `memriver serve` as a client meets it: how a session is set up and ended, what the
//! server says of itself, what it refuses, and what never reaches its stderr.

mod mcp_client;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::Path;

use mcp_client::{Server, World, call, cancel, initialize, no_process_is_starting, ping, world};
use memriver::protocol_text::{INSTRUCTIONS, SESSION_INSTRUCTIONS};
use memriver_core::models::session::Harness;
use memriver_core::repository::directories::DATABASE_FILENAME;
use serde_json::{Map, Value, json};

const HARNESSES: [&[&str]; 5] = [
    &[],
    &["--harness", "claude-code"],
    &["--harness", "codex"],
    &["--harness", "cursor"],
    &["--harness", "kiro"],
];
const TRACED: [&[(&str, &str)]; 2] = [&[], &[("RUST_LOG", "trace")]];
const FAILED: &str = "memriver: the MCP connection failed\n";
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

fn instructions(args: &[&str]) -> String {
    match args {
        [_, "claude-code" | "codex"] => format!("{INSTRUCTIONS}\n\n{SESSION_INSTRUCTIONS}"),
        _ => INSTRUCTIONS.to_string(),
    }
}

fn request(id: i64, method: &str, params: Value) -> String {
    let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    format!("{message}\n")
}

/// Started in `work`, with no session set up.
fn fresh(world: &World) -> Server {
    world.spawn(&["serve"], &[], &world.work)
}

/// The header `memory_index` answers with.
fn header(server: &mut Server) -> String {
    let index = server.answer("memory_index", json!({}));
    let index = index["result"].as_str().unwrap();
    index.lines().next().unwrap().to_string()
}

// --- what the server says of itself ---

#[test]
fn initialize_reports_memriver_and_the_crate_version_tools_only() {
    let world = world();
    let mut server = fresh(&world);
    let result = server.initialize();
    assert_eq!(
        result["serverInfo"],
        json!({"name": "memriver", "version": env!("CARGO_PKG_VERSION")})
    );
    assert_eq!(result["capabilities"], json!({"tools": {}}));
    assert_eq!(result["protocolVersion"], "2025-11-25");
    server.finish_quietly();
}

#[test]
fn each_registration_gets_its_instructions_and_the_nine_tools() {
    let world = world();
    let embedded: Value = serde_json::from_str(include_str!("../src/mcp/tools.json")).unwrap();
    assert_eq!(embedded.as_array().unwrap().len(), 9);
    for args in HARNESSES {
        let mut server = world.spawn(&[&["serve"], args].concat(), &[], &world.work);
        let result = server.initialize();
        assert_eq!(result["instructions"], instructions(args), "{args:?}");
        let listed = server.ask(request(1, "tools/list", json!({})));
        assert_eq!(listed["result"]["tools"], embedded, "{args:?}");
        server.finish_quietly();
    }
}

#[test]
fn server_discover_carries_the_same_instructions_and_versions() {
    let world = world();
    let meta = json!({VERSION: "2026-07-28", CAPABILITIES: {}});
    for args in HARNESSES {
        let mut server = world.spawn(&[&["serve"], args].concat(), &[], &world.work);
        let found = server.ask(request(1, "server/discover", json!({"_meta": meta})));
        let found = &found["result"];
        assert_eq!(found["instructions"], instructions(args), "{args:?}");
        assert_eq!(
            found["_meta"][SERVER_INFO],
            json!({"name": "memriver", "version": env!("CARGO_PKG_VERSION")})
        );
        assert_eq!(found["capabilities"], json!({"tools": {}}));
        let versions = found["supportedVersions"].as_array().unwrap();
        assert!(versions.contains(&json!("2025-11-25")) && versions.contains(&json!("2026-07-28")));
        server.finish_quietly();
    }
}

#[test]
fn the_revision_a_client_asks_for_is_answered() {
    let world = world();
    for (asked, answered) in [
        ("2024-11-05", "2024-11-05"),
        ("2025-03-26", "2025-03-26"),
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2026-07-28", "2025-11-25"),
        ("1999-01-01", "2025-11-25"),
    ] {
        let mut server = fresh(&world);
        let answer = server.ask(initialize(asked));
        assert_eq!(answer["result"]["protocolVersion"], answered, "{asked}");
        server.finish_quietly();
    }
}

/// What a request that comes without `initialize` is answered with: an error's code, or
/// the members of the result.
fn shape(answer: &Value) -> String {
    if let Some(code) = answer["error"]["code"].as_i64() {
        return code.to_string();
    }
    let members = answer["result"].as_object().unwrap();
    let mut names: Vec<&str> = members.keys().map(String::as_str).collect();
    names.sort();
    names.join(" ")
}

/// Pins what the SDK makes of every spelling: an update that changes one is noticed here.
#[test]
fn what_each_spelling_without_initialize_gets() {
    const DISCOVERED: &str =
        "_meta cacheScope capabilities instructions resultType supportedVersions ttlMs";
    const LISTED: &str = "cacheScope resultType tools ttlMs";
    const CALLED: &str = "content isError resultType structuredContent";
    const CALLED_OLD: &str = "content isError structuredContent";
    let no_params = "-32602";
    let both = |version: &str| json!({VERSION: version, CAPABILITIES: {}});
    let world = world();
    for (meta, [discover, list, called], served) in [
        (both("2026-07-28"), [DISCOVERED, LISTED, CALLED], true),
        (both("2025-11-25"), [DISCOVERED, "tools", CALLED_OLD], true),
        (both("2025-06-18"), [DISCOVERED, "tools", CALLED_OLD], true),
        (both("2025-03-26"), [DISCOVERED, "tools", CALLED_OLD], true),
        (both("2024-11-05"), [DISCOVERED, "tools", CALLED_OLD], true),
        (both("1999-01-01"), ["-32022"; 3], false),
        (json!({VERSION: "2026-07-28"}), [no_params; 3], false),
        (json!({CAPABILITIES: {}}), [no_params; 3], false),
        (
            json!({VERSION: "2026-07-28", CAPABILITIES: "{}"}),
            [no_params; 3],
            false,
        ),
        (Value::Null, [no_params; 3], false),
    ] {
        let params = |mut members: Map<String, Value>| {
            if !meta.is_null() {
                members.insert("_meta".to_string(), meta.clone());
            }
            Value::Object(members)
        };
        let plain = params(Map::new());
        let index = params(Map::from_iter([(
            "name".to_string(),
            json!("memory_index"),
        )]));
        for (method, params, wanted, serves_tools) in [
            ("server/discover", &plain, discover, false),
            ("tools/list", &plain, list, served),
            ("tools/call", &index, called, served),
        ] {
            let name = format!("{method} with {meta}");
            let mut server = fresh(&world);
            server.ping("before anything");
            let answer = server.ask(request(1, method, params.clone()));
            assert_eq!(shape(&answer), wanted, "{name}: {answer}");
            // once a tools request was served, each further request needs the two members,
            // and the revision has no `ping`
            let pong = shape(&server.ask(ping(&json!(2))));
            let with_both = request(3, "ping", json!({"_meta": both("2026-07-28")}));
            let pong_with_both = shape(&server.ask(with_both));
            let pongs = (pong.as_str(), pong_with_both.as_str());
            let wanted = if serves_tools {
                ("-32602", "-32601")
            } else {
                ("", "")
            };
            assert_eq!(pongs, wanted, "ping after {name}");
            // `initialize` is still answered, but it takes nothing of that back: a request
            // without the two members stays refused
            let result = server.initialize();
            assert_eq!(result["protocolVersion"], "2025-11-25", "{name}");
            let plain = [ping(&json!(4)), request(5, "tools/list", json!({}))]
                .map(|line| shape(&server.ask(line)));
            let wanted = if serves_tools {
                ["-32602", "-32602"]
            } else {
                ["", "tools"]
            };
            assert_eq!(plain, wanted, "after initialize after {name}");
            server.finish_quietly();
        }
    }
}

/// The SDK settles on the revision as soon as the two members are right, before anything
/// else of the request is looked at: also one that is refused then, by the SDK or here,
/// leaves a process that refuses plain requests, and `initialize` takes nothing of that
/// back. Only wrong members or an unknown revision settle nothing (`served` above).
#[test]
fn a_request_refused_after_its_members_settles_the_revision_too() {
    const SDK: &str = "invalid parameters for tools/call";
    const HERE: &str = "Invalid request parameters";
    let world = world();
    let meta = json!({VERSION: "2026-07-28", CAPABILITIES: {}});
    let index = json!({"name": "memory_index", "_meta": meta});
    for (method, mut params, member, value, refusal) in [
        (
            "tools/list",
            json!({"_meta": meta}),
            "cursor",
            json!(7),
            HERE,
        ),
        (
            "resources/list",
            json!({"_meta": meta}),
            "cursor",
            json!(7),
            HERE,
        ),
        ("tools/call", index.clone(), "task", json!(7), HERE),
        ("tools/call", index.clone(), "task", json!({}), HERE),
        ("tools/call", index, "arguments", json!(7), SDK),
    ] {
        params[member] = value;
        let mut server = fresh(&world);
        let answer = server.ask(request(1, method, params.clone()));
        assert_eq!(shape(&answer), "-32602", "{method} {params}");
        assert_eq!(answer["error"]["message"], refusal, "{method} {params}");
        assert_eq!(shape(&server.ask(ping(&json!(2)))), "-32602", "{method}");
        assert_eq!(server.initialize()["protocolVersion"], "2025-11-25");
        for meta in [Value::Null, meta.clone()] {
            let wanted = if meta.is_null() {
                "-32602"
            } else {
                "cacheScope resultType tools ttlMs"
            };
            let answer = server.ask(request(3, "tools/list", json!({"_meta": meta})));
            assert_eq!(shape(&answer), wanted, "after {method} {params}");
        }
        server.finish_quietly();
    }
}

/// memriver has no resources and no prompts and says so in its capabilities; a client may
/// ask for the lists all the same, and Codex does, without `initialize`.
#[test]
fn a_list_is_answered_unless_python_refuses_the_request() {
    let world = world();
    for (method, member, count) in [
        ("tools/list", "tools", 9),
        ("resources/list", "resources", 0),
        ("resources/templates/list", "resourceTemplates", 0),
        ("prompts/list", "prompts", 0),
    ] {
        let mut server = world.serve();
        let listed = server.ask(request(1, method, json!({})))["result"][member].clone();
        assert_eq!(listed.as_array().map(Vec::len), Some(count), "{method}");
        for cursor in [Value::Null, json!("x")] {
            let answer = server.ask(request(1, method, json!({"cursor": cursor})));
            assert_eq!(answer["result"], json!({member: listed}), "{method}");
        }
        for (name, value) in [
            ("cursor", json!(7)),
            ("cursor", json!({})),
            ("_meta", json!({"progressToken": 1.5})),
            ("task", json!(7)),
        ] {
            let answer = server.ask(request(1, method, json!({name: value})));
            assert_eq!(shape(&answer), "-32602", "{method} {name}: {answer}");
        }
        server.finish_quietly();

        let mut server = fresh(&world);
        let meta = json!({VERSION: "2026-07-28", CAPABILITIES: {"elicitation": {}}});
        let answer = server.ask(request(1, method, json!({"_meta": meta})));
        let listed = json!({
            "resultType": "complete", "ttlMs": 0, "cacheScope": "private", member: listed
        });
        assert_eq!(answer["result"], listed, "{method}");
        server.finish_quietly();
    }
}

#[test]
fn what_memriver_does_not_have_is_no_method() {
    let world = world();
    let mut server = world.serve();
    for (method, params) in [
        ("prompts/get", json!({"name": "x"})),
        ("resources/read", json!({"uri": "x://x"})),
        ("resources/subscribe", json!({"uri": "x://x"})),
        ("logging/setLevel", json!({"level": "info"})),
        ("no/such", json!({})),
    ] {
        let answer = server.ask(request(1, method, params));
        assert_eq!(shape(&answer), "-32601", "{method}: {answer}");
    }
    server.finish_quietly();
}

#[test]
fn a_2026_07_28_result_carries_result_type_and_an_older_one_does_not() {
    let world = world();
    for (meta, result_type) in [
        (
            json!({VERSION: "2026-07-28", CAPABILITIES: {}}),
            json!("complete"),
        ),
        (
            json!({VERSION: "2025-11-25", CAPABILITIES: {}}),
            Value::Null,
        ),
    ] {
        let mut server = fresh(&world);
        for (name, arguments, failed) in [
            ("memory_index", json!({}), false),
            ("memory_read", json!({}), true),
        ] {
            let params = json!({"name": name, "arguments": arguments, "_meta": meta});
            let answer = server.ask(request(1, "tools/call", params));
            assert_eq!(answer["result"]["isError"], failed);
            assert_eq!(answer["result"]["resultType"], result_type, "{answer}");
        }
        server.finish_quietly();
    }
    let mut server = world.serve();
    assert_eq!(
        server.result("memory_index", json!({}))["resultType"],
        Value::Null
    );
    server.finish_quietly();
}

// --- the start and the end ---

#[test]
fn bare_memriver_and_root_first_mean_serve() {
    let world = world();
    let root = world.root.to_str().unwrap();
    let work = world.work.to_str().unwrap();
    let equals = format!("--root={root}");
    for (args, cwd) in [
        (vec![], &world.work),
        (vec!["--root", root], &world.work),
        (vec![equals.as_str()], &world.work),
        (vec!["--project-dir", work], &world.tmp),
        (vec!["--root", root, "--project-dir", "work"], &world.tmp),
        (
            vec!["--project-dir", "work", "--harness", "kiro"],
            &world.tmp,
        ),
        (vec!["serve"], &world.work),
    ] {
        let mut server = world.spawn(&args, &[], cwd);
        server.initialize();
        assert!(
            header(&mut server).starts_with("project: demo ["),
            "{args:?}"
        );
        server.finish_quietly();
    }
}

#[test]
fn a_directory_server_keeps_the_project_it_started_with() {
    let world = world();
    let mut server = world.serve();
    let before = header(&mut server);
    world
        .sql()
        .execute_batch("UPDATE projects SET name = 'renamed'")
        .unwrap();
    assert_eq!(header(&mut server), before);
    server.finish_quietly();
}

#[test]
fn input_that_ends_before_a_session_exits_0_and_says_nothing() {
    let world = world();
    let meta = json!({"_meta": {VERSION: "2026-07-28", CAPABILITIES: {}}});
    for (said, answers) in [
        (String::new(), 0),
        (initialize("2025-11-25"), 1),
        (request(1, "server/discover", meta), 1),
        (request(1, "server/discover", json!({})), 1),
    ] {
        let mut server = fresh(&world);
        server.say(&said);
        let (lines, code, stderr) = server.finish();
        assert_eq!(
            (lines.len(), code, stderr.as_str()),
            (answers, 0, ""),
            "{said}"
        );
    }
}

#[test]
fn a_connection_that_cannot_be_set_up_is_one_fixed_line_and_exit_1() {
    // the input stays open: the process ends by itself
    let world = world();
    for said in [
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"x\":\"MARKER\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":1,\"message\":\"MARKER\"}}\n",
    ] {
        for env in TRACED {
            let mut server = world.spawn(&["serve"], env, &world.work);
            server.say(said);
            assert_eq!(server.code(), 1, "{said}");
            assert_eq!(server.stderr(), FAILED);
            assert_eq!(server.line(), None);
        }
    }
}

#[test]
fn settings_error_at_start_is_exit_1_with_one_stderr_line() {
    let world = world();
    let settings = world.root.join("settings.toml");
    for (text, env, line) in [
        (
            "max_body_chars = true\n",
            None,
            "settings.toml is invalid: field max_body_chars",
        ),
        ("= = =\n", None, "settings.toml"),
        (
            "",
            Some(("MEMRIVER_INDEX_BUDGET_LINES", "0")),
            "environment",
        ),
        (
            "[classifier]\nexecutor = \"MARKER\"\n",
            None,
            "classifier.executor",
        ),
        (
            "[classifier]\nexecutor = \"jev\"\nenabled = \"MARKER\"\n",
            None,
            "classifier.enabled",
        ),
        ("classifier = 5\n", None, "classifier"),
    ] {
        fs::write(&settings, text).unwrap();
        let mut server = world.spawn(&["serve"], env.as_slice(), &world.work);
        assert_eq!(server.code(), 1, "{text}");
        let stderr = server.stderr();
        assert!(
            stderr.starts_with("memriver: ") && stderr.contains(line) && !stderr.contains("MARKER"),
            "{text}: {stderr}"
        );
        assert_eq!(stderr.matches('\n').count(), 1, "{stderr}");
        assert_eq!(server.line(), None);
    }
    fs::remove_file(&settings).unwrap();
    fs::create_dir(&settings).unwrap();
    let mut server = world.spawn(&["serve"], &[], &world.work);
    assert_eq!(server.code(), 1);
    assert_eq!(
        server.stderr(),
        "memriver: settings.toml could not be read\n"
    );
}

// --- what never reaches stderr ---

#[test]
fn bad_arguments_leave_stderr_empty() {
    let world = world();
    for env in TRACED {
        let mut server = world.serve_with(&[], env);
        for (name, arguments, text) in [
            (
                "memory_write",
                json!({"content": "MARKER"}),
                "type: missing",
            ),
            ("memory_index", json!({"x": "MARKER"}), "x: unexpected"),
            ("memory_index", json!({"MARKER": 1}), "MARKER: unexpected"),
            (
                "memory_search",
                json!({"query": "MARKER", "limit": "MARKER"}),
                "limit: expected integer or null",
            ),
            (
                "memory_write",
                json!({"content": "MARKER", "type": "MARKER"}),
                "type: expected one of user, feedback, project, reference",
            ),
            (
                "memory_read",
                json!({"memory_id": ["MARKER"]}),
                "memory_id: expected string",
            ),
        ] {
            assert_eq!(
                server.refused(name, arguments),
                format!("invalid arguments for {name}: {text}")
            );
        }
        assert_eq!(
            server.refused("MARKER", json!({"x": "MARKER"})),
            "Unknown tool: 'MARKER'"
        );
        // refused for what stands around the arguments
        for (name, value) in [
            ("task", json!({"MARKER": "MARKER"})),
            ("task", json!("MARKER")),
            ("_meta", json!({"progressToken": ["MARKER"]})),
        ] {
            let mut params = json!({"name": "memory_index", "arguments": {"x": "MARKER"}});
            params[name] = value;
            let answer = server.ask(request(1, "tools/call", params));
            assert_eq!(
                answer["error"],
                json!({"code": -32602, "message": "Invalid request parameters", "data": ""})
            );
        }
        server.say("{\"jsonrpc\":\"2.0\",\"id\":1.0,\"method\":\"no/MARKER\"}\n");
        // refused before a tool is asked
        for arguments in ["\"MARKER\"", "[\"MARKER\"]"] {
            let answer = server.ask(call(&json!(1), "memory_index", arguments));
            assert_eq!(answer["error"]["code"], -32602);
        }
        server.finish_quietly();
    }
}

#[test]
fn messages_that_are_no_request_leave_stderr_empty() {
    let world = world();
    for env in TRACED {
        let mut server = world.spawn(&["serve"], env, &world.work);
        // before a session is set up
        let early = server.ask(call(&json!(1), "memory_index", "{\"x\":\"MARKER\"}"));
        assert_eq!(early["error"]["code"], -32602);
        server.initialize();
        let unknown = server.ask(request(2, "no/MARKER", json!({"x": "MARKER"})));
        assert_eq!(unknown["error"]["code"], -32601);
        server
            .say("{\"jsonrpc\":\"2.0\",\"method\":\"no/MARKER\",\"params\":{\"x\":\"MARKER\"}}\n");
        server.say(
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\
             \"params\":{\"requestId\":3,\"reason\":\"MARKER\"}}\n",
        );
        server.say(cancel(4));
        server.say("MARKER no JSON\n");
        server.say("{\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{\"x\":\"MARKER\"}}\n");
        let unreadable = server.ask("{\"id\":6,\"x\":\"MARKER\"}\n");
        assert_eq!(unreadable["error"]["code"], -32600);
        server.ping("still there");
        server.finish_quietly();
    }
}

#[test]
fn a_good_call_leaves_stderr_empty() {
    let world = world();
    for env in TRACED {
        let mut server = world.serve_with(&[], env);
        let written = server.answer(
            "memory_write",
            json!({"content": "MARKER body", "type": "project", "description": "MARKER"}),
        );
        let found = server.answer("memory_search", json!({"query": "MARKER", "limit": 1}));
        assert_eq!(found["result"][0]["id"], written["id"]);
        let id = written["id"].clone();
        let deleted = json!({"memory_id": id, "expected_version": 1});
        assert_eq!(
            server.answer("memory_delete", deleted),
            json!({"deleted": id})
        );
        // refusals an agent is expected to meet leave no line either
        let again = server.refused("memory_read", json!({"memory_id": id}));
        assert_eq!(again, format!("no such entry: {}", id.as_str().unwrap()));
        server.finish_quietly();
    }
}

#[test]
fn an_unexpected_failure_is_one_line_and_is_answered_when_nobody_reads_stderr() {
    let world = world();
    let mut server = world.serve();
    let mut unread = world.serve_without_stderr();
    fs::write(world.root.join(DATABASE_FILENAME), "no database").unwrap();
    for server in [&mut server, &mut unread] {
        let id = "mmmmmmmmmm";
        assert_eq!(
            server.refused("memory_read", json!({"memory_id": id})),
            format!("could not read entry: {id}")
        );
        assert_eq!(
            server.refused("memory_search", json!({"query": "MARKER"})),
            "could not read the memory store"
        );
    }
    let (_, code, stderr) = server.finish();
    assert_eq!(
        (code, stderr.as_str()),
        (
            0,
            "memory_read failed: storage-failure\nmemory_search failed: storage-failure\n"
        )
    );
    assert_eq!(unread.finish().1, 0);
}

// --- numbers as they stand on the line ---

#[test]
fn a_number_beside_a_whole_one_is_refused_and_the_row_stays() {
    let world = world();
    let mut server = world.serve();
    let mut written = || {
        let write = json!({"content": "one", "type": "project"});
        server.answer("memory_write", write)["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (first, third) = (written(), written());
    let update = |id: &str, version: &str| {
        let arguments = format!(
            "{{\"memory_id\":\"{id}\",\"expected_version\":{version},\"content\":\"at {version}\"}}"
        );
        call(&json!(1), "memory_update", &arguments)
    };
    let delete = |id: &str, version: &str| {
        let arguments = format!("{{\"memory_id\":\"{id}\",\"expected_version\":{version}}}");
        call(&json!(1), "memory_delete", &arguments)
    };
    let search = |limit: &str| {
        call(
            &json!(1),
            "memory_search",
            &format!("{{\"query\":\"one\",\"limit\":{limit}}}"),
        )
    };
    for version in ["1", "2"] {
        assert_eq!(
            server.ask(update(&third, version))["result"]["isError"],
            false
        );
    }
    let row = |id: &str| -> (i64, String, bool) {
        let sql = "SELECT version, body, deleted_at IS NOT NULL FROM memories WHERE id = ?1";
        let read = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
        world.sql().query_row(sql, [id], read).unwrap()
    };
    let integer = "expected_version: expected integer";
    for (line, problem) in [
        (
            search("0.9999999999999999"),
            "limit: expected integer or null",
        ),
        (search("1.5"), "limit: expected integer or null"),
        (update(&first, "0.9999999999999999"), integer),
        (update(&first, "1.5"), integer),
        (delete(&first, "0.9999999999999999"), integer),
        (delete(&first, "1.5"), integer),
        (update(&third, "3.00000000000000025"), integer),
        (delete(&third, "3.00000000000000025"), integer),
    ] {
        let answer = server.ask(&line);
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.ends_with(problem), "{line}: {answer}");
    }
    assert_eq!(row(&first), (1, "one".to_string(), false));
    assert_eq!(row(&third), (3, "at 2".to_string(), false));
    let found = server.ask(search("1.0"));
    assert_eq!(
        found["result"]["structuredContent"]["result"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        server.ask(update(&first, "1.0"))["result"]["structuredContent"]["version"],
        2
    );
    assert_eq!(
        server.ask(delete(&third, "3.0"))["result"]["isError"],
        false
    );
    assert_eq!(row(&first), (2, "at 1.0".to_string(), false));
    assert!(row(&third).2);
    server.finish_quietly();
}

// --- a store of an older schema ---

#[test]
fn a_store_of_an_older_schema_is_pythons_sentence_in_both_modes() {
    let world = world();
    let claude = world.session(Harness::ClaudeCode, "s-1");
    let sessions = world.services().session;
    sessions.record_tool_call(&claude, "call-1", None).unwrap();
    world
        .sql()
        .execute_batch("PRAGMA user_version = 4")
        .unwrap();
    let file = world.root.join(DATABASE_FILENAME);
    let before = fs::read(&file).unwrap();
    let old = "The memory store is at schema version 4, which this memriver does not support; \
               no change was made.";
    for args in HARNESSES {
        let mut server = world.serve_with(args, &[]);
        let names_sessions = matches!(args, [_, "claude-code" | "codex"]);
        // the call is in the store, and there is no CLAUDE_CODE_SESSION_ID: the answer is
        // the store's, not "no session"
        let meta = json!({
            "claudecode/toolUseId": "call-1", "x-codex-turn-metadata": {"session_id": "s-1"},
        });
        for (name, arguments) in [
            ("memory_index", json!({})),
            ("memory_read", json!({"memory_id": "0000000000"})),
            ("memory_search", json!({"query": "q"})),
            ("memory_write", json!({"content": "c", "type": "project"})),
            (
                "memory_update",
                json!({"memory_id": "0000000000", "expected_version": 1, "content": "c"}),
            ),
            (
                "memory_delete",
                json!({"memory_id": "0000000000", "expected_version": 1}),
            ),
            ("session_search", json!({})),
            ("session_confirm", json!({})),
            ("session_register", json!({})),
        ] {
            let params = json!({"name": name, "arguments": arguments, "_meta": meta});
            let answer = server.ask(request(1, "tools/call", params));
            let wanted = if name.starts_with("session_") && !names_sessions {
                "session tools are not available for this harness registration"
            } else {
                old
            };
            let text = &answer["result"]["content"][0]["text"];
            assert_eq!(
                (text, &answer["result"]["isError"]),
                (&json!(wanted), &json!(true))
            );
        }
        server.finish_quietly();
    }
    assert_eq!(fs::read(&file).unwrap(), before);
}

// --- a directory whose name is not UTF-8 ---

/// Binds `directory` as the project `name`.
fn bind(world: &World, name: &str, directory: &Path) {
    let _alone = no_process_is_starting();
    let projects = world.services().project;
    let plan = projects.plan_root(directory, None).unwrap();
    projects.init_project(name, &plan).unwrap();
}

/// The header of a server started in `directory`, and of one that is given it as
/// `--project-dir`, through a link whose own name is UTF-8.
fn headers(world: &World, directory: &Path) -> [String; 2] {
    let link = world.tmp.join("link");
    symlink(directory, &link).unwrap();
    let given = ["serve", "--project-dir", link.to_str().unwrap()];
    [
        world.spawn(&["serve"], &[], directory),
        world.spawn(&given, &[], &world.tmp),
    ]
    .map(|mut server| {
        server.initialize();
        let header = header(&mut server);
        server.finish_quietly();
        header
    })
}

/// A directory below `parent` whose name is not UTF-8, and beside it the one a lossy
/// conversion of its name would give. None where the file system refuses such a name.
fn odd_directory(parent: &Path) -> Option<[std::path::PathBuf; 2]> {
    let odd = parent.join(OsStr::from_bytes(b"a\xffb"));
    fs::create_dir_all(parent).unwrap();
    if let Err(error) = fs::create_dir(&odd) {
        if cfg!(target_os = "linux") {
            panic!("{error}");
        }
        eprintln!("skipped: this file system takes no such name ({error})");
        return None;
    }
    let lossy = parent.join("a\u{fffd}b");
    fs::create_dir(&lossy).unwrap();
    Some([odd, lossy])
}

#[test]
fn a_directory_that_is_not_utf8_never_has_the_project_of_its_lossy_spelling() {
    let world = world();
    let Some([odd, lossy]) = odd_directory(&world.tmp.join("outside")) else {
        return;
    };
    bind(&world, "lossy", &lossy);
    for header in headers(&world, &odd) {
        assert!(header.starts_with("project: none"), "{header}");
    }
}

#[test]
fn a_directory_that_is_not_utf8_has_the_project_of_the_registered_root_above_it() {
    let world = world();
    let Some([odd, lossy]) = odd_directory(&world.work) else {
        return;
    };
    bind(&world, "lossy", &lossy);
    for header in headers(&world, &odd) {
        assert!(header.starts_with("project: demo ["), "{header}");
    }
}

// --- the classifier, until it is built ---

const ENABLED: &str = "[classifier]\nexecutor = \"jev\"\n";

/// A server over a store whose settings are `settings`, and one memory in its project.
fn with_settings(world: &World, settings: &str) -> (Server, String) {
    let file = world.root.join("settings.toml");
    let _ = fs::remove_file(&file);
    let mut server = world.serve();
    let write = json!({"content": "kept", "type": "project"});
    let id = server.answer("memory_write", write)["id"]
        .as_str()
        .unwrap()
        .to_string();
    server.finish_quietly();
    fs::write(&file, settings).unwrap();
    (world.serve(), id)
}

#[test]
fn enabled_classifier_refuses_every_agent_write_and_update_until_it_is_built() {
    let world = world();
    let (mut server, id) = with_settings(&world, ENABLED);
    let refusal = "the content classifier could not check this text (not-built); no change was \
                   made; see memriver doctor";
    let write = server.refused("memory_write", json!({"content": "new", "type": "project"}));
    let update = server.refused(
        "memory_update",
        json!({"memory_id": id, "expected_version": 1, "content": "new"}),
    );
    assert_eq!((write.as_str(), update.as_str()), (refusal, refusal));
    assert_eq!(world.bodies(), ["kept"]);
    // what carries no new text is not asked about
    let delete = json!({"memory_id": id, "expected_version": 1});
    assert_eq!(
        server.answer("memory_delete", delete),
        json!({"deleted": id})
    );
    server.finish_quietly();
}

#[test]
fn disabled_or_absent_classifier_changes_nothing() {
    for settings in ["", "[classifier]\nexecutor = \"jev\"\nenabled = false\n"] {
        writes_go_through(settings);
    }
}

#[test]
fn agent_writes_false_lets_agent_writes_through() {
    writes_go_through(&format!("{ENABLED}agent_writes = false\n"));
}

fn writes_go_through(settings: &str) {
    let world = world();
    let (mut server, id) = with_settings(&world, settings);
    server.answer("memory_write", json!({"content": "new", "type": "project"}));
    let update = json!({"memory_id": id, "expected_version": 1, "content": "changed"});
    assert_eq!(server.answer("memory_update", update)["version"], 2);
    server.finish_quietly();
    assert_eq!(world.bodies(), ["changed", "new"]);
}
