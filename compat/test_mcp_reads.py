"""What an agent reads through the MCP server, and what each side says of itself.

Both servers run over copies of one store the Python implementation wrote, on revision
2025-11-25 of the protocol, and are asked the same. What may differ is named: `allow=`.
"""

from __future__ import annotations

import json
import math
import random
import sqlite3
from decimal import Decimal, localcontext
from pathlib import Path

import pytest

from .harness import Case, Completed, seed_store, snapshot
from .mcp_client import Client, Servers
from .test_hooks import hook

HARNESSES = (None, "claude-code", "codex", "cursor", "kiro")
EITHER_OPENING = pytest.mark.usefixtures("opening")


@pytest.fixture
def case(tmp_path: Path) -> Case:
    return Case(tmp_path, seed=seed_store(tmp_path))


def seeded(case: Case, **columns: object) -> str:
    """The id of the one seeded memory with these columns, the same on both sides."""
    found = [row["id"] for row in snapshot(case.py.root).tables["memories"]
             if all(row[name] == value for name, value in columns.items())]
    assert len(found) == 1, (columns, found)
    return found[0]


def codex(session_id: object) -> dict:
    """The `_meta` of a Codex call made in this session."""
    return {"x-codex-turn-metadata": {"session_id": session_id}}


def session(case: Case, session_id: str, cwd: Path, *, harness: str = "codex",
            source: str = "startup") -> dict:
    """A session started in `cwd` on both sides; the `_meta` of a Codex call in it."""
    hook(case, "session-start", harness,
         {"session_id": session_id, "source": source, "cwd": str(cwd)}, cwd)
    return codex(session_id)


def test_both_sides_negotiate_the_pinned_revision(case: Case) -> None:
    servers = {(side, harness): Client(side, harness=harness, cwd=case.work / "proj")
               for harness in HARNESSES for side in (case.py, case.rs)}

    def said(client: Client) -> Completed:
        result = client.initialize()        # which asserts the revision on each side
        info = result.pop("serverInfo")
        lines = [result.pop("instructions"), f"name: {info.pop('name')}",
                 f"version: {json.dumps(info.pop('version'))}",
                 f"capabilities: {json.dumps(result.pop('capabilities'))}", f"rest: {info} {result}"]
        for tool in client.ask("tools/list")["result"]["tools"]:
            lines += [f"tool: {tool.pop('name')}", tool.pop("description"),
                      f"annotations: {json.dumps(tool.pop('annotations', None))}",
                      f"_meta: {json.dumps(tool.pop('_meta', None))}", json.dumps(tool)]
        assert client.close() == 0
        return Completed("\n".join(lines).encode(), b"", 0)

    from memriver.protocol_text import INSTRUCTIONS, SESSION_INSTRUCTIONS
    for harness in HARNESSES:
        py, rs = (said(servers[side, harness]) for side in (case.py, case.rs))
        case.assert_same_output(py, rs, allow=("server-info", "fastmcp-meta", "tool-annotations"))
        assert rs.stdout.count(b"\ntool: ") == 9
        expected = INSTRUCTIONS
        if harness in ("claude-code", "codex"):
            expected += "\n\n" + SESSION_INSTRUCTIONS
        assert rs.stdout.startswith(f"{expected}\nname: memriver\n".encode())


@EITHER_OPENING
def test_what_one_directory_reads(case: Case) -> None:
    proj = case.work / "proj"
    deploy = seeded(case, description="deploy script location")
    with Servers(case, harness="cursor", cwd=proj) as both:
        for arguments in ({}, {"tag": None}, {"tag": ""}, {"tag": "testing"}, {"tag": "network"},
                          {"tag": "no such tag"}, {"tag": "Testing"}):
            text = both.same("memory_index", arguments)["content"][0]["text"]
            assert text.startswith("project: demo proj ["), arguments
        for arguments, hits in [
            ({"query": "deploy"}, None), ({"query": "release train"}, None),
            ({"query": "release train", "limit": 3}, 3), ({"query": "release", "limit": 1}, 1),
            ({"query": "release", "limit": 0}, 1), ({"query": "release", "limit": -5}, 1),
            ({"query": "release", "limit": 1000}, None), ({"query": "release", "limit": None}, None),
            ({"query": ""}, 0), ({"query": "リリース"}, 1), ({"query": "部署"}, 1),
            ({"query": "strasse"}, 1), ({"query": "FILE"}, None), ({"query": "🚀"}, 1),
            ({"query": "ａｂｃ"}, 1), ({"query": "testing port"}, None),
            ({"query": "nothing holds this"}, 0), ({"query": "language user's"}, None),
        ]:
            found = both.same("memory_search", arguments)["structuredContent"]["result"]
            assert hits is None or len(found) == hits, (arguments, found)
        for columns in ({"description": "deploy script location"}, {"description": "日本語のメモ"},
                        {"description": "emoji 🚀 cue"}, {"description": "derived from the deploy note"},
                        {"description": "testing: port check"}, {"type": "user"}):
            memory_id = seeded(case, **columns)
            read = both.same("memory_read", {"memory_id": memory_id})
            assert read["structuredContent"]["id"] == memory_id
        for memory_id in ("zzzzzzzzzz", "", "no id", deploy.upper(), deploy + " ", "a\nb"):
            assert both.refused("memory_read", {"memory_id": memory_id}).startswith("no such entry")
        for tool in ("session_search", "session_confirm", "session_register"):
            both.refused(tool)
        assert both.refused("no_such_tool", {"query": "x"}) == "Unknown tool: 'no_such_tool'"
    case.assert_same_store()


@EITHER_OPENING
def test_the_index_in_every_kind_of_directory(case: Case) -> None:
    work = case.work
    (work / "other" / ".git").write_text("not what git writes\n")
    first_lines = []
    for where in ({"cwd": work / "proj" / "sub"}, {"cwd": work / "repo-linked" / "deep"},
                  {"cwd": work / "other"}, {"cwd": work},
                  {"cwd": work, "args": ("--project-dir", str(work / "repo"))}):
        with Servers(case, **where) as both:
            text = both.same("memory_index")["content"][0]["text"]
            both.same("memory_search", {"query": "testing"})
        first_lines.append(text.splitlines()[0].split(" ")[1])
    assert first_lines == ["demo", "none", "none", "none", "repo"]


@EITHER_OPENING
def test_arguments_left_out_or_null(case: Case) -> None:
    def both_ways(both: Servers, tool: str, meta: dict | None) -> None:
        for arguments in ({}, {"arguments": None}):
            given = {"name": tool, **arguments, **({"_meta": meta} if meta else {})}
            py, rs = (both.clients[side].ask("tools/call", given)["result"] for side in (case.py, case.rs))
            assert (py["isError"], rs["isError"]) == (False, False), (given, py, rs)
            assert py["structuredContent"] == rs["structuredContent"]
            assert py["content"] == rs["content"]
    with Servers(case, cwd=case.work / "proj") as both:
        both_ways(both, "memory_index", None)
    meta = session(case, "left-out", case.work / "proj")
    with Servers(case, harness="codex") as both:
        for tool in ("memory_index", "session_register", "session_confirm"):
            both_ways(both, tool, meta)
        both.same("session_search", meta=meta)
        for arguments in ({}, {"arguments": None}):
            given = {"name": "session_search", **arguments, "_meta": meta}
            found = [both.clients[side].ask("tools/call", given)["result"]["structuredContent"]["result"]
                     for side in (case.py, case.rs)]
            assert [[item["session_id"] for item in items] for items in found] == [["left-out"]] * 2


@EITHER_OPENING
def test_bad_arguments_are_refused_by_both_each_in_its_own_words(case: Case) -> None:
    with Servers(case, cwd=case.work / "proj") as both:
        for tool, arguments in [
            ("memory_read", {}), ("memory_read", {"memory_id": 7}), ("memory_read", {"memory_id": None}),
            ("memory_read", {"memory_id": ["x"]}), ("memory_read", {"memory_id": "x", "more": 1}),
            ("memory_index", {"tag": 7}), ("memory_index", {"tags": "x"}),
            ("memory_search", {}), ("memory_search", {"query": "x", "limit": "two"}),
            ("memory_search", {"query": "x", "limit": 1.5}), ("memory_search", {"query": "x", "limit": []}),
            ("memory_write", {"content": "x"}), ("memory_write", {"content": "x", "type": "global"}),
            ("memory_write", {"content": "x", "type": "user", "sync": "maybe"}),
            ("memory_write", {"content": "x", "type": "user", "description": None}),
            ("memory_update", {"memory_id": "x", "content": "x"}),
            ("memory_update", {"memory_id": "x", "content": "x", "expected_version": None}),
            ("memory_delete", {"memory_id": "x", "expected_version": "one"}),
            ("memory_delete", {"memory_id": {"a": 1}, "expected_version": 1}),
            ("session_confirm", {"session_id": "x"}), ("session_search", {"limit": {}}),
        ]:
            both.refused(tool, arguments, allow=("argument-errors",))
        # what Python's library converts, this server refuses: a schema's type is meant
        for tool, arguments in [
            ("memory_search", {"query": "x", "limit": "2"}), ("memory_search", {"query": "x", "limit": True}),
            ("memory_write", {"content": "", "type": "user", "sync": "false"}),
        ]:
            py, rs = (both.clients[side].call(tool, arguments) for side in (case.py, case.rs))
            assert not py["content"] or "validation error" not in py["content"][0]["text"]
            assert rs["content"][0]["text"].startswith(f"invalid arguments for {tool}: ")
    case.assert_same_store()


def taken(client: Client, tool: str, arguments: str) -> bool:
    """Whether the server accepts the call's arguments, given as they stand on the wire."""
    sent = client.send("tools/call", {"name": tool}, arguments)
    if any(word in arguments for word in ("NaN", "Infinity")) and client.side.impl is not client.side.case.py.impl:
        after = client.send("tools/list")
        assert client.hear()["id"] == after     # no JSON: no answer, and nothing was done
        return False
    answer = client.plain("tools/call", client.answer_to(sent))
    if "error" in answer:
        assert answer["error"]["code"] == -32600
        return False
    text = json.dumps(answer["result"]["content"])
    return "validation error" not in text and "invalid arguments" not in text


# as it is written -> whether Python takes it as a limit, as a version, and Rust as either
NUMBERS = {
    **dict.fromkeys(["1.0", "1e2", "1E2", "-0.0", "-0", "0.0", "9223372036854775807",
                     "-9223372036854775808", "9223372036854774784.0", "-9223372036854774784.0",
                     "9007199254740993.0", "1000000000000000000.0", "1.0000000000000000001"],
                    (True, True, True)),
    **dict.fromkeys(["1.5", "1e30", "-1e30", "9223372036854775807.0", "9223372036854775808.0",
                     "-9223372036854775808.0"], (False, False, False)),
    # beyond 64 bits in digits, or no number JSON knows: Rust is the stricter one
    **dict.fromkeys(["9223372036854775808", "-9223372036854775809", "18446744073709551615",
                     "18446744073709551616", "1" + "0" * 30, "-1" + "0" * 30, "1" + "0" * 400],
                    (True, True, False)),
    **dict.fromkeys(["1e400", "-1e400", "NaN", "Infinity"], (True, False, False)),
}


def fractions() -> list[str]:
    """Numbers beside whole ones: on both sides of the middle between a whole number and the
    float next to it, and any others written with a fraction and an exponent."""
    some = random.Random(7)
    found = ["0.9999999999999999", "0.99999999999999994", "0.99999999999999995", "3.00000000000000025",
             "3.00000000000000024", "3.00000000000000022", "1e-400", "0e5", "1.0e0", "10e-1", "15e-1",
             "9007199254740992.5", "9007199254740993.5", "4503599627370496.5", "4503599627370497.25",
             "123456789012345678.9", "0.1e1", "9223372036854775807.4", "9223372036854774784.3"]
    with localcontext() as context:
        context.prec = 60
        for _ in range(200):
            whole = some.choice([1, 2, 3, 5, 7, 10, 100, 4096, 10**6, 10**9, 10**12, 2**52 - 1])
            whole *= some.randint(1, 9)
            part = some.choice(["0.3", "0.49", "0.5", "0.51", "0.999", "1", "1.0001", "1.5", "2"])
            away = Decimal(math.ulp(float(whole))) / 2 * Decimal(part) * some.choice([1, -1])
            found.append(f"{Decimal(whole) + away:f}")
    found += [f"{some.randint(1, 9)}.{some.randint(0, 10 ** some.randint(1, 25))}e{some.randint(0, 20)}"
              for _ in range(60)]
    return list(dict.fromkeys(found))


@EITHER_OPENING
def test_a_number_python_refuses_is_never_acted_on(case: Case) -> None:
    # no entry has this id, so a version that is taken changes nothing
    places = [("memory_search", '{{"query":"x","limit":{}}}'),
              ("memory_update", '{{"memory_id":"zzzzzzzzzz","content":"x","expected_version":{}}}'),
              ("memory_delete", '{{"memory_id":"zzzzzzzzzz","expected_version":{}}}')]
    with Servers(case, cwd=case.work / "proj") as both:
        py, rs = (both.clients[side] for side in (case.py, case.rs))
        for written, (limit, version, rust) in NUMBERS.items():
            for (tool, arguments), python in zip(places, (limit, version, version)):
                given = arguments.format(written)
                assert (taken(py, tool, given), taken(rs, tool, given)) == (python, rust), (tool, written)
        for tool, arguments in places:
            answers = {written: (taken(py, tool, arguments.format(written)),
                                 taken(rs, tool, arguments.format(written))) for written in fractions()}
            assert {written: answer for written, answer in answers.items() if answer[0] != answer[1]} == {}
            assert {answer[0] for answer in answers.values()} == {True, False}


@EITHER_OPENING
def test_what_a_request_for_a_list_gets(case: Case) -> None:
    answered = [{}, {"cursor": None}, {"cursor": "x"}, {"cursor": ""}, {"more": 1}, {"_meta": {"progressToken": 1}}]
    refused = [{"cursor": 7}, {"cursor": True}, {"cursor": {}}, {"_meta": {"progressToken": 1.5}}, {"task": 7}]
    with Servers(case, cwd=case.work / "proj") as both:
        for method, names, count in [("tools/list", "tools", 9), ("prompts/list", "prompts", 0),
                                     ("resources/list", "resources", 0),
                                     ("resources/templates/list", "resourceTemplates", 0)]:
            for params in answered:
                py, rs = ([item["name"] for item in client.ask(method, params)["result"][names]]
                          for client in both.clients.values())
                assert py == rs and len(py) == count, (method, params, py, rs)
            for params in refused:
                py, rs = (client.ask(method, params)["error"] for client in both.clients.values())
                assert py == rs, (method, params, py, rs)


def test_input_that_ends_early_is_no_failure(case: Case) -> None:
    hello = ('{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25",'
             '"capabilities":{},"clientInfo":{"name":"compat","version":"0"}}}')
    discover = '{"jsonrpc":"2.0","id":1,"method":"server/discover"%s}'
    of_2026 = ',"params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",' \
              '"io.modelcontextprotocol/clientCapabilities":{}}}'
    started = []
    for lines in ([], [hello], [discover % of_2026], [discover % ""]):
        pair = [Client(side) for side in (case.py, case.rs)]
        started.append((lines, pair))
        for client in pair:
            for line in lines:
                client.say(line)
    for lines, pair in started:
        assert [client.close() for client in pair] == [0, 0], lines


@EITHER_OPENING
@pytest.mark.parametrize("harness", [None, "codex"])
def test_a_store_of_an_older_schema_is_one_sentence(case: Case, harness: str | None) -> None:
    meta = session(case, "older", case.work / "proj") if harness else None
    files = []
    for side in (case.py, case.rs):
        with sqlite3.connect(side.root / "memriver.db") as store:
            store.execute("PRAGMA user_version = 4")
        store.close()
        files.append((side, (side.root / "memriver.db").read_bytes()))
    some = {"memory_id": "zzzzzzzzzz"}
    with Servers(case, harness=harness, cwd=case.work / "proj") as both:
        words = {both.refused(tool, arguments, meta=meta) for tool, arguments in [
            ("memory_index", {}), ("memory_read", some), ("memory_search", {"query": "x"}),
            ("memory_write", {"content": "x", "type": "user"}),
            ("memory_update", {**some, "content": "x", "expected_version": 1}),
            ("memory_delete", {**some, "expected_version": 1})]}
        for tool in ("session_search", "session_confirm", "session_register") if harness else ():
            words.add(both.refused(tool, meta=meta))
    assert len(words) == 1 and words.pop().startswith("The memory store is at schema version 4, ")
    assert all((side.root / "memriver.db").read_bytes() == before for side, before in files)
