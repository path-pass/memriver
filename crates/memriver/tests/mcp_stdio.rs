//! The transport of the MCP server, over the binary's stdin and stdout. Nothing here
//! knows what `mcp/stdio.rs` is made of: once the SDK's own transport passes these tests,
//! that file can go.

mod mcp_client;

use std::collections::BTreeSet;
use std::thread;
use std::time::{Duration, Instant};

use mcp_client::{World, at, call, cancel, initialize, ping, world, write};
use memriver_core::models::session::Harness;
use serde_json::{Value, json};

/// A line that is no message but has an `id`: the transport itself answers it.
const UNREADABLE: &str = "{\"id\":1}\n";

fn invalid_request(id: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32600, "message": "invalid request"}})
}

#[test]
fn stdout_carries_only_protocol_messages() {
    let world = world();
    let mut server = world.spawn(&["serve"], &[], &world.work);
    server.say(initialize("2025-11-25"));
    server.say("no message\n");
    server.say(write(1, "a fact"));
    server.say(call(&json!(2), "memory_read", "{}"));
    server.say(call(&json!(3), "nope", "{}"));
    server.say("{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"no/such\"}\n");
    server.say(ping(&json!(5)));
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str()), (0, ""));
    let ids: BTreeSet<String> = lines.iter().map(|line| line["id"].to_string()).collect();
    assert_eq!(lines.len(), 6);
    assert_eq!(
        ids,
        BTreeSet::from(["\"initialize\"", "1", "2", "3", "4", "5"].map(str::to_string))
    );
    assert!(lines.iter().all(|line| line["jsonrpc"] == "2.0"));
}

/// What one raw line is answered with.
enum Answer {
    Nothing,
    /// A result that is no tool's failure.
    Answered(Value),
    /// A tool's failure with this text.
    Failed(Value, &'static str),
    Error(Value, i64),
}

#[test]
fn every_kind_of_raw_line_has_its_answer_and_the_next_ping_too() {
    use Answer::{Answered, Error, Failed, Nothing};
    let search = |id: i64, arguments: &str| call(&json!(id), "memory_search", arguments);
    let limit =
        |id: i64, token: &str| search(id, &format!("{{\"query\":\"q\",\"limit\":{token}}}"));
    let no_integer = "invalid arguments for memory_search: limit: expected integer or null";
    let index = |id: i64, arguments: &str| call(&json!(id), "memory_index", arguments);
    let digits = |zeros: usize| format!("1{}", "0".repeat(zeros));
    let nested = |levels: usize| "[".repeat(levels) + &"]".repeat(levels);
    let plain = |id: &str| format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n");
    let big = "a".repeat(17 << 20);
    let mut bad_byte = search(203, "{\"query\":\"?\"}").into_bytes();
    let at = bad_byte.iter().position(|byte| *byte == b'?').unwrap();
    bad_byte[at] = 0xff;
    let without_params = |id: i64, rest: &str| {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\"{rest}}}\n")
    };
    let rows: Vec<(&str, Vec<u8>, Answer)> = vec![
        ("limit 1.0", limit(100, "1.0").into(), Answered(json!(100))),
        (
            "limit 10^30 in digits",
            limit(101, &digits(30)).into(),
            Failed(json!(101), no_integer),
        ),
        (
            "limit 1e30",
            limit(102, "1e30").into(),
            Failed(json!(102), no_integer),
        ),
        (
            "limit of 331 digits",
            limit(103, &digits(330)).into(),
            Error(json!(103), -32600),
        ),
        (
            "limit 1e400",
            limit(104, "1e400").into(),
            Error(json!(104), -32600),
        ),
        ("limit NaN", limit(105, "NaN").into(), Nothing),
        ("limit Infinity", limit(106, "Infinity").into(), Nothing),
        (
            "nested 123 levels",
            limit(200, &nested(123)).into(),
            Failed(json!(200), no_integer),
        ),
        (
            "nested 125 levels",
            limit(201, &nested(125)).into(),
            Error(json!(201), -32600),
        ),
        (
            "a lone surrogate",
            search(202, r#"{"query":"\ud83d"}"#).into(),
            Error(json!(202), -32600),
        ),
        (
            "a byte that is not UTF-8",
            bad_byte,
            Error(json!(203), -32600),
        ),
        ("an empty line", "\n".into(), Nothing),
        ("only blanks", "   \n".into(), Nothing),
        ("no JSON", "garbage\n".into(), Nothing),
        (
            "half a message",
            "{\"jsonrpc\":\"2.0\",\"id\":204,\"method\":\"ping\"\n".into(),
            Nothing,
        ),
        (
            "a list of messages",
            format!("[{}]\n", plain("205").trim()).into(),
            Nothing,
        ),
        (
            "a byte order mark before a ping",
            format!("\u{feff}{}", plain("206")).into(),
            Nothing,
        ),
        (
            "a ping with CR LF",
            plain("207").replace('\n', "\r\n").into(),
            Answered(json!(207)),
        ),
        (
            "arguments left out",
            without_params(300, r#","params":{"name":"memory_index"}"#).into(),
            Answered(json!(300)),
        ),
        (
            "arguments null",
            index(301, "null").into(),
            Answered(json!(301)),
        ),
        (
            "arguments {}",
            index(302, "{}").into(),
            Answered(json!(302)),
        ),
        (
            "arguments a string",
            index(303, "\"a\"").into(),
            Error(json!(303), -32602),
        ),
        (
            "arguments a list",
            index(304, "[1]").into(),
            Error(json!(304), -32602),
        ),
        (
            "arguments null, unknown tool",
            call(&json!(305), "nope", "null").into(),
            Failed(json!(305), "Unknown tool: 'nope'"),
        ),
        (
            "arguments null, no name",
            without_params(306, r#","params":{"arguments":null}"#).into(),
            Error(json!(306), -32602),
        ),
        (
            "params null",
            without_params(307, r#","params":null"#).into(),
            Error(json!(307), -32602),
        ),
        (
            "an unknown method",
            plain("400").replace("ping", "no/such").into(),
            Error(json!(400), -32601),
        ),
        (
            "an unknown notification",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/no-such\"}\n".into(),
            Nothing,
        ),
        (
            "an answer to no question",
            "{\"jsonrpc\":\"2.0\",\"id\":401,\"result\":{}}\n".into(),
            Nothing,
        ),
        (
            "no method",
            "{\"jsonrpc\":\"2.0\",\"id\":402}\n".into(),
            Error(json!(402), -32600),
        ),
        (
            "no jsonrpc",
            "{\"id\":403,\"method\":\"ping\"}\n".into(),
            Error(json!(403), -32600),
        ),
        (
            "jsonrpc 1.0",
            plain("404").replace("2.0", "1.0").into(),
            Error(json!(404), -32600),
        ),
        (
            "id a string",
            plain("\"405\"").into(),
            Answered(json!("405")),
        ),
        ("id null", plain("null").into(), Nothing),
        ("id 1.5", plain("1.5").into(), Nothing),
        ("id negative", plain("-7").into(), Answered(json!(-7))),
        ("id 2^63", plain("9223372036854775808").into(), Nothing),
        ("id 10^30", plain(&digits(30)).into(), Nothing),
        (
            "initialize a second time",
            initialize("2025-11-25").into(),
            Answered(json!("initialize")),
        ),
        (
            "17 MiB, id first",
            index(500, &format!("{{\"x\":\"{big}\"}}")).into(),
            Failed(
                json!(500),
                "invalid arguments for memory_index: x: unexpected",
            ),
        ),
        (
            "17 MiB, id last",
            format!(
                "{{\"method\":\"tools/call\",\"params\":{{\"name\":\"memory_index\",\
                \"arguments\":{{\"x\":\"{big}\"}}}},\"jsonrpc\":\"2.0\",\"id\":501}}\n"
            )
            .into(),
            Failed(
                json!(501),
                "invalid arguments for memory_index: x: unexpected",
            ),
        ),
    ];
    let world = world();
    let mut server = world.serve();
    for (name, line, answer) in rows {
        server.say(line);
        // a tool's answer may come after that of a later ping: wait for it first
        let heard = match &answer {
            Nothing => None,
            _ => Some(server.hear()),
        };
        server.ping(name);
        let Some(heard) = heard else { continue };
        let (id, as_wanted) = match &answer {
            Nothing => unreachable!(),
            Answered(id) => (
                id,
                heard["result"].is_object() && heard["result"]["isError"] != true,
            ),
            Failed(id, text) => (
                id,
                heard["result"]["isError"] == true
                    && heard["result"]["content"] == json!([{"type": "text", "text": text}]),
            ),
            Error(id, code) => (id, heard["error"]["code"] == *code),
        };
        assert!(as_wanted && heard["id"] == *id, "{name}: {heard}");
        if let Error(id, -32600) = &answer {
            assert_eq!(heard, invalid_request(id.clone()), "{name}");
        }
    }
    server.finish_quietly();
}

/// What stands around the arguments, and the SDK's types drop or take for something else.
/// Judged by the stored rows, and by the answer: the refusal is Python's, word for word.
#[test]
fn a_call_with_a_task_or_no_real_progress_token_is_not_carried_out() {
    let refused = [
        r#","task":{}"#,
        r#","task":{"ttl":2000}"#,
        r#","task":{"ttl":1}"#,
        r#","task":{"ttl":1.0}"#,
        r#","task":{"ttl":-0}"#,
        r#","task":{"ttl":-0.0}"#,
        r#","task":{"ttl":"x"}"#,
        r#","task":true"#,
        r#","task":false"#,
        r#","task":0"#,
        r#","task":5"#,
        r#","task":"""#,
        r#","task":[]"#,
        r#","t\u0061sk":{}"#,
        r#","task":null,"task":{}"#,
        r#","task":null,"t\u0061sk":{}"#,
        r#","task":{},"_meta":{"progressToken":[]}"#,
        r#"},"params":{%GOOD%,"task":{}"#,
        r#","_meta":{"progressToken":[]}"#,
        r#","_meta":{"progressToken":{}}"#,
        r#","_meta":{"progressToken":1.5}"#,
        r#","_meta":{"progressToken":0.9999999999999999}"#,
        r#","_meta":{"progressToken":1.0}"#,
        r#","_meta":{"progressToken":1e19}"#,
        r#","_meta":{"progressToken":18446744073709551616}"#,
        r#","_meta":{"progressToken":-9223372036854775808.0}"#,
        r#","_meta":{"progress\u0054oken":[]}"#,
        r#","_meta":{"progressToken":1,"progressToken":[]}"#,
        r#","_meta":{},"_meta":{"progressToken":[]}"#,
    ];
    let taken = [
        "",
        r#","task":null"#,
        r#","tasks":{}"#,
        r#","task":{},"task":null"#,
        r#","task":{}},"params":{%GOOD%"#,
        r#","_meta":{"progressToken":null}"#,
        r#","_meta":{"progressToken":"t"}"#,
        r#","_meta":{"progressToken":true}"#,
        r#","_meta":{"progressToken":-7}"#,
        r#","_meta":{"progressToken":18446744073709551615}"#,
        r#","_meta":{"progressToken":-9223372036854775808}"#,
        r#","_meta":{"progressToken":[],"progressToken":1}"#,
        r#","_meta":{"progressToken":[]},"_meta":{}"#,
    ];
    let refusal = json!({"jsonrpc": "2.0", "id": 1,
        "error": {"code": -32602, "message": "Invalid request parameters", "data": ""}});
    let world = world();
    let mut server = world.serve();
    let rows = refused.iter().map(|row| (row, false));
    for (beside, carried_out) in rows.chain(taken.iter().map(|row| (row, true))) {
        let mut kept = |body: &str| {
            let some = json!({"content": body, "type": "project"});
            server.answer("memory_write", some)["id"].clone()
        };
        let (updated, deleted) = (kept("updated"), kept("deleted"));
        for (tool, arguments) in [
            (
                "memory_write",
                json!({"content": "written", "type": "project"}),
            ),
            (
                "memory_update",
                json!({"memory_id": updated, "expected_version": 1, "content": "new"}),
            ),
            (
                "memory_delete",
                json!({"memory_id": deleted, "expected_version": 1}),
            ),
        ] {
            let good = format!(r#""name":"{tool}","arguments":{arguments}"#);
            let params = format!("{{%GOOD%{beside}}}").replace("%GOOD%", &good);
            let answer = server.ask(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{params}}}\n"
            ));
            match carried_out {
                true => assert_eq!(answer["result"]["isError"], false, "{beside}: {answer}"),
                false => assert_eq!(answer, refusal, "{beside}"),
            }
            server.ping(tool);
        }
        let sql = world.sql();
        let found: (i64, i64, i64) = sql
            .query_row(
                "SELECT (SELECT count(*) FROM memories WHERE body = 'written'),
                    (SELECT version FROM memories WHERE id = ?1),
                    (SELECT version FROM memories WHERE id = ?2)",
                [&updated, &deleted].map(|id| id.as_str().unwrap()),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        let wanted = if carried_out { (1, 2, 2) } else { (0, 1, 1) };
        assert_eq!(found, wanted, "{beside}");
        sql.execute("DELETE FROM memories WHERE body = 'written'", [])
            .unwrap();
    }
    server.finish_quietly();
}

#[test]
fn a_float_is_no_id_and_gets_no_answer() {
    let world = world();
    let mut server = world.serve();
    for id in [
        "1.5",
        "71.0",
        "7e1",
        "9007199254740992.0",
        "1e-999",
        "-0",
        "-0.0",
    ] {
        for line in [
            write(71, "no").replace("\"id\":71", &format!("\"id\":{id}")),
            ping(&json!(71)).replace("71", id),
            // no message; then not even JSON for the parser, and the `id` is looked for alone
            format!("{{\"id\":{id}}}\n"),
            format!("{{\"id\":{id},\"x\":1e400}}\n"),
        ] {
            assert!(line.contains(id), "{line}");
            server.say(line);
            server.ping(id);
        }
    }
    server.finish_quietly();
    assert_eq!(world.bodies(), [""; 0]);
}

#[test]
fn a_float_beside_the_same_whole_number_takes_no_answer_away() {
    let world = world();
    let mut server = world.serve();
    let store = world.held();
    server.say(write(71, "slow"));
    for id in ["71.0", "71.000000000000001"] {
        server.say(write(71, "no").replace("\"id\":71", &format!("\"id\":{id}")));
    }
    server.ping("all are read");
    drop(store);
    let answer = server.hear();
    assert_eq!(
        (&answer["id"], &answer["result"]["isError"]),
        (&json!(71), &json!(false))
    );
    server.finish_quietly();
    assert_eq!(world.bodies(), ["slow"]);
}

/// The protocol forbids it. As in Python both are carried out; the SDK sends one answer.
#[test]
fn two_calls_with_the_same_id_are_both_carried_out() {
    let world = world();
    let mut server = world.serve();
    let store = world.held();
    server.say(write(1, "one"));
    server.say(write(1, "two"));
    server.ping("both have begun");
    drop(store);
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert_eq!(lines.len(), 1, "{lines:?}"); // of which of the two is open
    assert_eq!(
        (&lines[0]["id"], &lines[0]["result"]["isError"]),
        (&json!(1), &json!(false))
    );
    assert_eq!(world.bodies(), ["one", "two"]);
}

#[test]
fn a_last_line_without_a_line_break_is_carried_out_and_answered() {
    let world = world();
    let mut server = world.serve();
    server.say(write(1, "last words").trim_end());
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert_eq!(lines.len(), 1);
    assert_eq!(
        (&lines[0]["id"], &lines[0]["result"]["isError"]),
        (&json!(1), &json!(false))
    );
    assert_eq!(world.bodies(), ["last words"]);
}

#[test]
fn arguments_left_out_or_null_work_for_the_tools_that_need_none() {
    let world = world();
    world.session(Harness::Codex, "s-1");
    let mut server = world.serve_with(&["--harness", "codex"], &[]);
    let meta = r#""_meta":{"x-codex-turn-metadata":{"session_id":"s-1"}}"#;
    for tool in [
        "memory_index",
        "session_search",
        "session_confirm",
        "session_register",
    ] {
        for arguments in ["", r#""arguments":null,"#] {
            let answer = server.ask(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\
                 \"params\":{{\"name\":\"{tool}\",{arguments}{meta}}}}}\n"
            ));
            let result = &answer["result"];
            assert_eq!(result["isError"], false, "{tool} {arguments}: {answer}");
            // the session named in `_meta` was found, also beside `null`
            let shown = match tool {
                "session_search" => result["structuredContent"]["result"][0]["session_id"] == "s-1",
                _ => result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("project: demo ["),
            };
            assert!(shown, "{tool} {arguments}: {answer}");
        }
    }
    server.finish_quietly();
}

#[test]
fn a_write_in_flight_at_the_end_of_input_is_committed_and_answered() {
    let world = world();
    let mut server = world.serve();
    let store = world.held();
    server.say(write(1, "in flight"));
    server.ping("it has begun");
    server.close_input();
    thread::sleep(Duration::from_millis(300));
    assert!(server.is_running());
    drop(store);
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert_eq!(
        (lines.len(), &lines[0]["result"]["isError"]),
        (1, &json!(false))
    );
    assert_eq!(world.bodies(), ["in flight"]);
}

/// A write that takes longer than the 5 s the SDK waits for answers: another process holds
/// the store for 3.5 s, and one that reads keeps the commit waiting until 7 s.
fn a_slow_write(end_it: impl FnOnce(&World, &mut mcp_client::Server)) {
    let world = world();
    let mut server = world.serve();
    let reader = world.sql();
    reader.execute_batch("BEGIN").unwrap();
    let rows = "SELECT count(*) FROM memories";
    let _: i64 = reader.query_row(rows, [], |row| row.get(0)).unwrap();
    let (start, writer) = (Instant::now(), world.held());
    server.say(write(1, "slow words"));
    server.ping("it has begun");
    end_it(&world, &mut server);
    at(start, 3.5);
    drop(writer);
    at(start, 7.0);
    assert!(server.is_running());
    drop(reader);
    assert_eq!(server.code(), 0);
    assert_eq!(server.stderr(), "");
    assert_eq!(world.bodies(), ["slow words"]);
}

#[test]
fn a_started_write_is_stored_when_the_input_ends() {
    a_slow_write(|_, server| server.close_input());
}

#[test]
fn a_started_write_is_stored_when_stdout_is_lost() {
    a_slow_write(|_, server| {
        server.lose_stdout();
        server.say(ping(&json!("nobody hears the answer")));
        thread::sleep(Duration::from_millis(500));
        // the input stays open: this is not carried out, and the process ends by itself
        server.say(write(2, "too late"));
    });
}

#[test]
fn two_answers_larger_than_the_pipe_arrive_whole_after_the_end_of_input() {
    let world = world();
    let mut server = world.serve();
    let ids = BTreeSet::from(["a".repeat(300_000), "b".repeat(300_000)]);
    for id in &ids {
        server.say(ping(&json!(id)));
    }
    thread::sleep(Duration::from_millis(500));
    server.close_input();
    // longer than the 5 s the SDK waits for answers
    thread::sleep(Duration::from_secs(8));
    assert!(server.is_running());
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str(), lines.len()), (0, "", 2));
    let heard = lines
        .iter()
        .map(|line| line["id"].as_str().unwrap().to_string());
    assert_eq!(heard.collect::<BTreeSet<_>>(), ids);
}

#[test]
fn after_a_failed_answer_the_line_behind_it_is_not_carried_out() {
    // The order of the two cannot be forced. Without the protection the write was carried
    // out in 8 or more of 24 processes, every time.
    let both = UNREADABLE.to_string() + &write(2, "behind it");
    let worlds: Vec<World> = (0..25).map(|_| world()).collect();
    let mut servers: Vec<_> = worlds.iter().map(World::serve).collect();
    for server in &mut servers[1..] {
        server.lose_stdout();
    }
    for server in &mut servers {
        server.say(&both);
    }
    let carried_out = |(world, server): (&World, &mut mcp_client::Server)| {
        assert_eq!((server.code(), server.stderr().as_str()), (0, ""));
        !world.bodies().is_empty()
    };
    let with_a_reader = &mut servers[0];
    assert_eq!(with_a_reader.hear(), invalid_request(json!(1)));
    assert_eq!(with_a_reader.hear()["result"]["isError"], false);
    with_a_reader.close_input();
    let ran: Vec<bool> = worlds.iter().zip(&mut servers).map(carried_out).collect();
    let wanted: Vec<bool> = (0..25).map(|n| n == 0).collect();
    assert_eq!(ran, wanted);
}

#[test]
fn no_line_is_read_before_our_own_answer_is_out() {
    let world = world();
    let mut server = world.serve();
    // more than the pipe holds: every later answer waits
    server.say(ping(&json!("a".repeat(300_000))));
    let store = world.held();
    server.say(write(1, "slow"));
    thread::sleep(Duration::from_millis(500));
    server.say(UNREADABLE.to_string() + &write(2, "behind it"));
    thread::sleep(Duration::from_millis(500));
    drop(store);
    // the answer of the slow write is ready while ours still waits
    let end = Instant::now() + Duration::from_secs(20);
    while world.bodies().is_empty() {
        assert!(Instant::now() < end, "the slow write is not stored");
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(500));
    server.lose_stdout();
    assert_eq!((server.code(), server.stderr().as_str()), (0, ""));
    assert_eq!(world.bodies(), ["slow"]);
}

/// 40 writes that wait for the store, and `last`, which waits for its turn.
fn forty_writes_and(
    world: &World,
    last: impl AsRef<[u8]>,
) -> (mcp_client::Server, rusqlite::Connection) {
    let mut server = world.serve();
    let store = world.held();
    for n in 1..=40 {
        server.say(write(n, &format!("{n:02}")));
    }
    server.say(last);
    server.ping("40 have begun");
    (server, store)
}

fn numbered(last: i64) -> Vec<String> {
    (1..=last).map(|n| format!("{n:02}")).collect()
}

#[test]
fn a_waiting_call_is_not_carried_out_once_stdout_is_lost() {
    let world = world();
    let (mut server, store) = forty_writes_and(&world, write(41, "41"));
    server.lose_stdout();
    server.say(ping(&json!("nobody hears the answer")));
    thread::sleep(Duration::from_secs(1));
    drop(store);
    assert_eq!((server.code(), server.stderr().as_str()), (0, ""));
    assert_eq!(world.bodies(), numbered(40));
}

#[test]
fn a_waiting_call_is_carried_out_when_only_the_input_ends() {
    let world = world();
    // a call that needs no lock: it only has to begin within the 5 s the SDK waits, and is
    // not in the way of the 40
    let index = call(&json!(41), "memory_index", "{}");
    let (mut server, store) = forty_writes_and(&world, index);
    server.close_input();
    thread::sleep(Duration::from_millis(300));
    drop(store);
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str()), (0, ""));
    let waited: Vec<_> = lines.iter().filter(|line| line["id"] == 41).collect();
    assert_eq!(waited.len(), 1);
    assert_eq!(waited[0]["result"]["isError"], false);
    assert_eq!(world.bodies(), numbered(40));
}

#[test]
fn a_call_cancelled_before_it_begins_is_never_carried_out() {
    let world = world();
    let mut server = world.serve();
    for n in 1..=20 {
        let pair = write(n, "cancelled") + &cancel(n);
        assert!(pair.len() <= 512, "arrives in one piece");
        server.say(pair);
    }
    let answer = server.ask(write(21, "live"));
    assert_eq!(
        (&answer["id"], &answer["result"]["isError"]),
        (&json!(21), &json!(false))
    );
    server.finish_quietly();
    assert_eq!(world.bodies(), ["live"]);
}

#[test]
fn a_call_cancelled_while_it_waits_is_never_carried_out() {
    let world = world();
    let (mut server, store) = forty_writes_and(&world, write(41, "41"));
    server.say(cancel(41));
    server.ping("it is cancelled");
    drop(store);
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str(), lines.len()), (0, "", 40));
    assert_eq!(world.bodies(), numbered(40));
}

#[test]
fn a_cancelled_call_gets_no_response_and_the_connection_stays_usable() {
    let world = world();
    let mut server = world.serve();
    let store = world.held();
    server.say(write(1, "it has begun"));
    server.ping("before");
    server.say(cancel(1));
    server.ping("after");
    drop(store);
    // it has begun, so it runs to its end; only its answer is not sent
    let answer = server.ask(write(2, "live"));
    assert_eq!(
        (&answer["id"], &answer["result"]["isError"]),
        (&json!(2), &json!(false))
    );
    server.finish_quietly();
    assert_eq!(world.bodies(), ["it has begun", "live"]);
}

/// The SDK's reading; Python ignores such a cancellation.
#[test]
fn a_cancellation_with_a_float_is_one_of_the_rounded_number() {
    let world = world();
    let (mut server, store) = forty_writes_and(&world, write(41, "41"));
    server.say(cancel(41).replace("41", "41.0"));
    server.ping("it is cancelled");
    drop(store);
    let (lines, code, stderr) = server.finish();
    assert_eq!((code, stderr.as_str(), lines.len()), (0, "", 40));
    assert_eq!(world.bodies(), numbered(40));
}

#[test]
fn a_line_cut_inside_a_character_survives_another_answer() {
    let world = world();
    let mut server = world.serve();
    let store = world.held();
    server.say(write(1, "slow"));
    let line = ping(&json!("é-1"));
    let cut = line.find('é').unwrap() + 1;
    server.say(&line.as_bytes()[..cut]);
    drop(store);
    assert_eq!(server.hear()["id"], 1);
    assert_eq!(server.ask(&line.as_bytes()[cut..])["id"], "é-1");
    server.ping("and the next");
    server.finish_quietly();
}
