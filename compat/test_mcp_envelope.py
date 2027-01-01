"""What stands around the arguments of a `tools/call`: every member of the request the Python
libraries know, and some they do not, each with null and with every type that is wrong,
given twice, or spelled with an escape.

Each line asks for a write, then for an update, then for a delete. What counts is the
store: no line may be carried out by the Rust server and not by the Python one. Its SDK
drops and changes members before the server sees them, so an update of it that drops one
more is noticed here.
"""

from __future__ import annotations

import json
from collections.abc import Callable
from pathlib import Path

import pytest

from .harness import Case, Side, seed_store, snapshot
from .mcp_client import Client, Servers, shown

ANY = ["null", "true", "false", "0", "1", "1.5", '""', '"MARKER"', "[]", '["MARKER"]', "{}", '{"MARKER":1}']
DIGITS = "1" + "0" * 60
GOOD = '"name":%NAME%,"arguments":%ARGUMENTS%'      # what every line holds unless it says otherwise


def line(more: str = "", *, params: str = f"{{{GOOD}%MORE%}}", jsonrpc: str = '"2.0"', id: str = "%ID%",
         method: str = '"tools/call"', top: str = "") -> str:
    """A request; `more` ends its `params`, `top` the whole."""
    return (f'{{"jsonrpc":{jsonrpc},"id":{id},"method":{method},'
            f'"params":{params.replace("%MORE%", more)}{top}}}')


def task(*values: str) -> list[str]:
    return [line(f',"task":{value}') for value in values]


def meta(name: str, *values: str) -> list[str]:
    return [line(f',"_meta":{{"{name}":{value}}}') for value in values]


def token(*values: str) -> list[str]:
    return meta("progressToken", *values)


# what the libraries know in `_meta` beside `progressToken`, and what memriver reads there
IN_META = ["client_id", "traceparent", "tracestate", "baggage", "fastmcp.traceparent", "x-codex-turn-metadata",
           "claudecode/toolUseId", "io.modelcontextprotocol/related-task", "io.modelcontextprotocol/clientInfo",
           "io.modelcontextprotocol/clientCapabilities", "io.modelcontextprotocol/logLevel",
           "io.modelcontextprotocol/subscriptionId"]

# Both sides answer, and in the same words.
SAME = [
    line(),
    *task(*(value for value in ANY if value[0] != "{"), '{"ttl":"MARKER"}', '{"ttl":1.5}', '{"ttl":[]}'),
    line(',"task":{},"task":null'), line(r',"t\u0061sk":{},"task":null'),
    line(',"task":{},"_meta":{"progressToken":[]}'), line(',"task":1,"_meta":{"progressToken":1}'),
    line(params=f'{{"task":{{}}}},"params":{{{GOOD}}}'),
    *token(*ANY, "-1", "1e19", "1e30", "0.9999999999999999", "9223372036854775808.0", "-9223372036854775808.0",
           "-9223372036854777856.0", "9223372036854775807", "9223372036854775808", "18446744073709551615",
           "-9223372036854775808"),
    line(r',"_meta":{"progress\u0054oken":[]}'),
    line(',"_meta":{"progressToken":[],"progressToken":1}'), line(',"_meta":{"progressToken":1,"progressToken":[]}'),
    line(',"_meta":{"progressToken":[]},"_meta":{}'), line(',"_meta":{},"_meta":{"progressToken":[]}'),
    line(',"_meta":null'), line(',"_meta":{}'), line(',"_meta":{},"_meta":{}'), line(',"_meta":null,"_meta":{}'),
    *meta("fastmcp", *ANY, '{"version":null}', '{"version":"1"}', '{"version":"9"}', '{"version":9}',
          '{"version":true}', '{"version":[]}', '{"version":["x"]}', '{"version":{"eq":"9"}}'),
    *(made for name in IN_META for made in meta(name, *ANY, '{"taskId":"t"}', '{"session_id":1}')),
    *meta("io.modelcontextprotocol/protocolVersion", "null", "true", "1", "1.5", "[]", "{}", '"2025-11-25"',
          '"2024-11-05"'),
    *(line(f',"{name}":{value}') for name in ("unknown", "tasks") for value in ANY),
    line(',"requestState":"x"'), line(',"inputResponses":{}'),
    line(f',{GOOD}'), line(params='{"name":"nope","name":%NAME%,"arguments":{},"arguments":%ARGUMENTS%}'),
    line(params=f'{{}},"params":{{{GOOD}}}'),
    *(line(top=f',"{name}":{value}') for name in ("task", "_meta", "extensions", "unknown", "name", "arguments")
      for value in ANY),
    line(top=',"jsonrpc":"2.0"'), line(top=',"id":%ID%'), line(id='null,"id":%ID%'), line(top=',"method":"tools/call"'),
    line(method='"tools/list","method":"tools/call"'),
    line(id='"text"'), line(id='""'), line(id="-7"), line(id="9223372036854775807"),
    f"  {line()} \t",
]

# Neither side carries it out, and neither says a word: to both a float is no `id`.
SILENT = [
    *(line(id=value) for value in ("null", "1.5", "71.0", "7e1", "-0.0", "9007199254740992.0", "1e-999")),
    line().replace('"id":%ID%,', ""),
]

# Neither side carries it out. What they answer differs, and one may say nothing.
NOT_CARRIED_OUT = [
    # no tool of memriver runs as a task: a tool's failure in Python, in Rust a request refused
    *task("{}", '{"MARKER":1}', '{"ttl":2000}', '{"ttl":null}', '{"ttl":0}', '{"ttl":-1}', '{"ttl":1}', '{"ttl":1.0}',
          '{"ttl":-0}', '{"ttl":-0.0}', '{"ttl":true}', '{"ttl":2000,"more":1}'),
    line(r',"t\u0061sk":{}'), line(',"task":null,"task":{}'), line(r',"task":null,"t\u0061sk":{}'),
    line(params=f'{{}},"params":{{{GOOD},"task":{{}}}}'),
    *(line(',"task":{}', params=f'{{"name":{name},"arguments":{arguments}%MORE%}}') for name, arguments in (
        ("%NAME%", "null"), ("%NAME%", "[]"), ("%NAME%", '{"MARKER":1}'), ('"nope"', "%ARGUMENTS%"))),
    line(',"task":{},"_meta":1'),
    *(line(f',"_meta":{value}') for value in ANY if value[0] not in "n{"),
    *(line(params=f'{{"name":{value},"arguments":%ARGUMENTS%}}') for value in [*ANY, '"memory_writes"']),
    *(line(params=f'{{"name":%NAME%,"arguments":{value}}}') for value in ANY),
    line(params='{"arguments":%ARGUMENTS%}'), line(params='{"name":%NAME%}'),
    line(params=f'{{{GOOD},"arguments":{{}}}}'),
    *(line(params=value) for value in ANY),
    line().replace(f',"params":{{{GOOD}}}', ""),
    *(line(jsonrpc=value) for value in [*ANY, '"1.0"', '"2.0 "', "2.0", "2"]),
    line().replace('"jsonrpc":"2.0",', ""),
    *(line(method=value) for value in [*ANY, '"tools/Call"', '"tools/call "', '"tools/call","method":"tools/list"']),
    *(line(id=value) for value in ("true", "false", "[]", "{}")),
    *token(r'"\ud800"'),
    line(top=',"error":{"code":1,"message":"x"}'),
    f"[{line()}]", f"\ufeff{line()}", f"{line()} x",
]

# Only Python carries it out. The code of Rust's error; None: no answer.
STRICTER = {
    -32600: [*(line(top=f',"{name}":{value}') for name in ("result", "error") for value in ANY),
             *token("1e400")],
    -32602: [*token("1.0", "0.0", "-0", "-0.0", "1e3", "1e18", "1.0000000000000001", "9007199254740993.0",
                    "9223372036854774784.0", DIGITS, "18446744073709551616", "-9223372036854775809"),
             line(',"task":{},"_meta":{"fastmcp":"x"}'),
             *(line(f',"requestState":{value}') for value in ANY if value[0] != '"'),
             *(line(f',"inputResponses":{value}') for value in ANY if value[0] != "{"),
             *meta("io.modelcontextprotocol/protocolVersion", '"2026-07-28"')],
    -32022: meta("io.modelcontextprotocol/protocolVersion", '""', '"x"', '"1999-01-01"'),
    None: [line(id=value) for value in ("-0", "9223372036854775808", "18446744073709551616", DIGITS)],
}


@pytest.fixture
def case(tmp_path: Path) -> Case:
    return Case(tmp_path, seed=seed_store(tmp_path))


def victims(case: Case, count: int) -> None:
    case.step(lambda side: side.api(f"""
services.memory.apply([Create(project_id("demo proj"), "project", f"{{what}} {{n}}", "a fact")
                       for n in range({count}) for what in ("updated", "deleted")], changed_by="human")
"""))


def tell(client: Client, lines: list[str], hear: Callable[[int], object]) -> list:
    """Each line for a write, an update and a delete of its own; what `hear`, given the
    number of the line, makes of each answer."""
    ids = {row["description"]: row["id"] for row in snapshot(client.side.root).tables["memories"]}
    heard = []
    for n, text in enumerate(lines):
        for tool, arguments in (
                ("memory_write", {"content": "c", "type": "project", "description": f"written {n}"}),
                ("memory_update", {"memory_id": ids[f"updated {n}"], "expected_version": 1, "content": "new"}),
                ("memory_delete", {"memory_id": ids[f"deleted {n}"], "expected_version": 1})):
            client._id += 1
            client.say(text.replace("%ID%", str(client._id)).replace("%NAME%", json.dumps(tool))
                       .replace("%ARGUMENTS%", json.dumps(arguments)))
            heard.append(hear(n))
    return heard


def no_success(client: Client, *, silent: bool = False) -> None:
    """What was just said is answered with an error at most, or not at all if `silent`:
    a ping is answered meanwhile."""
    client._id += 1
    client.say(f'{{"jsonrpc":"2.0","id":{client._id},"method":"ping"}}')
    while (message := client.hear()).get("id") != client._id:
        assert "method" in message or not silent, message
        assert "result" not in message or message["result"].get("isError") is not False, message


def carried_out(side: Side, count: int) -> list[list[bool]]:
    """For each line: written, updated, deleted."""
    rows = {row["description"]: row for row in snapshot(side.root).tables["memories"]}
    return [[f"written {n}" in rows, rows[f"updated {n}"]["version"] == 2, rows[f"deleted {n}"]["version"] == 2]
            for n in range(count)]


def test_every_line_is_carried_out_by_both_or_by_neither(case: Case) -> None:
    victims(case, len(SAME))
    heard: dict[Side, list[dict]] = {}

    def told(side: Side) -> None:
        client = both.clients[side]
        heard[side] = tell(client, SAME, lambda _: client.hear())
    with Servers(case, harness="kiro", cwd=case.work / "proj") as both:
        case.step(told)
    for n, (py, rs) in enumerate(zip(heard[case.py], heard[case.rs], strict=True)):
        tool = ("memory_write", "memory_update", "memory_delete")[n % 3]
        if "result" in py and "result" in rs:
            py, rs = (case.rendered(side, shown(answer["result"]), tool)
                      for side, answer in ((case.py, py), (case.rs, rs)))
        assert py == rs, SAME[n // 3]
    case.assert_same_store()
    done = carried_out(case.rs, len(SAME))
    assert done[0] == [True] * 3
    assert all(len(set(row)) == 1 for row in done)
    assert b"MARKER" not in both.clients[case.rs].stderr()


def test_no_line_that_python_refuses_is_carried_out(case: Case) -> None:
    lines = SILENT + NOT_CARRIED_OUT
    victims(case, len(lines))
    with Servers(case, harness="kiro", cwd=case.work / "proj") as both:
        for client in both.clients.values():
            tell(client, lines, lambda n, client=client: no_success(client, silent=n < len(SILENT)))
    case.assert_same_store()
    assert carried_out(case.rs, len(lines)) == [[False] * 3] * len(lines)
    assert b"MARKER" not in both.clients[case.rs].stderr()


def test_the_lines_only_python_carries_out_are_these(case: Case) -> None:
    wanted, lines = zip(*((code, text) for code, texts in STRICTER.items() for text in texts), strict=True)
    victims(case, len(lines))

    def refused(client: Client, n: int) -> int | None:
        return no_success(client, silent=True) if wanted[n] is None else client.hear()["error"]["code"]
    with Servers(case, harness="kiro", cwd=case.work / "proj") as both:
        py, rs = (both.clients[side] for side in (case.py, case.rs))
        assert all(answer["result"]["isError"] is False for answer in tell(py, lines, lambda _: py.hear()))
        assert tell(rs, lines, lambda n: refused(rs, n)) == [code for code in wanted for _ in range(3)]
    assert carried_out(case.py, len(lines)) == [[True] * 3] * len(lines)
    assert carried_out(case.rs, len(lines)) == [[False] * 3] * len(lines)
    assert b"MARKER" not in rs.stderr()
