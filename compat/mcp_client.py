"""A client for the running MCP server of either implementation.

`Client` speaks to one process. `Servers` runs the same registration on both sides of a
`Case`, asks both the same and compares the answers. Nothing here knows a tool: what an
answer may differ in is declared in `harness.OUTPUTS` and `differences.py`.

A client opens a connection in one of two ways: with `initialize`, which both servers know,
or as Codex and Claude Code do by now, which only the Rust one knows: with
`server/discover`, and with the revision and the client's capabilities in every request.
A test that uses the fixture `opening` runs with either; `Servers.newer` is the switch.
"""

from __future__ import annotations

import json
import threading
from collections.abc import Callable
from pathlib import Path
from typing import Self

from .harness import OUTPUTS, Case, Completed, Side, start

REVISION = "2025-11-25"     # of the protocol: what every client here asks for
# what stands in the `_meta` of every request of a client that sends no `initialize`
NEWER = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
         "io.modelcontextprotocol/clientCapabilities": {"elicitation": {}},
         "io.modelcontextprotocol/clientInfo": {"name": "compat", "version": "0"}}
DEADLINE_S = 120            # how long one server may live; then it is killed
# the tools whose answer is no object: Python's library says so in `_meta`
WRAPPED = ("memory_index", "memory_search", "session_search")


class Client:
    """One server of `side`, started and not yet spoken to."""

    def __init__(self, side: Side, *, harness: str | None = None, cwd: Path | None = None,
                 args: tuple[str, ...] = (), extra_env: dict[str, str] | None = None,
                 newer: bool = False) -> None:
        self.side, self.newer, self._id = side, newer, 0
        registration = ["--harness", harness] if harness else []
        self._log = side.root.with_name(f"{side.root.name}.stderr")
        with self._log.open("ab") as stderr:
            self.process = start(
                side.impl, ["serve", *registration, *args], home=side.case.home, root=side.root,
                cwd=cwd or side.case.work, stderr=stderr,
                # without it the Python server asks pypi.org for a newer release of its library
                extra_env={"FASTMCP_CHECK_FOR_UPDATES": "off", **(extra_env or {})})
        self._deadline = threading.Timer(DEADLINE_S, self.process.kill)
        self._deadline.daemon = True
        self._deadline.start()

    def say(self, line: str) -> None:
        self.process.stdin.write(line.encode() + b"\n")
        self.process.stdin.flush()

    def hear(self) -> dict:
        """The next message. Anything else on stdout is a failure, and so is the end."""
        line = self.process.stdout.readline()
        assert line, f"the server ended; its stderr: {self.stderr()[-2000:]}"
        return json.loads(line)

    def stderr(self) -> bytes:
        """What every server of this side has said there so far."""
        return self._log.read_bytes()

    def answer_to(self, ident: int) -> dict:
        while (message := self.hear()).get("id") != ident:
            assert "method" in message, f"an answer to nothing: {message}"
        return message

    def send(self, method: str, params: dict | None = None, arguments: str | None = None) -> int:
        """Sends a request; its id. `arguments` are those of a tool, sent as they are written."""
        self._id += 1
        params = dict(params or {})
        if self.newer:
            params["_meta"] = {**NEWER, **(params.get("_meta") or {})}
        written = json.dumps(params, ensure_ascii=False)
        if arguments is not None:
            written = f'{written[:-1]},"arguments":{arguments}}}'
        self.say(f'{{"jsonrpc":"2.0","id":{self._id},"method":"{method}","params":{written}}}')
        return self._id

    def plain(self, method: str, answer: dict) -> dict:
        """The answer without what the newer revision adds to a result, which must be there."""
        if self.newer and "result" in answer:
            result = answer["result"]
            assert result.pop("resultType") == "complete", answer
            if method != "tools/call":
                assert (result.pop("ttlMs"), result.pop("cacheScope")) == (0, "private"), answer
        return answer

    def ask(self, method: str, params: dict | None = None) -> dict:
        """The answer to one request."""
        return self.plain(method, self.answer_to(self.send(method, params)))

    def open(self) -> None:
        if not self.newer:
            self.initialize()
            return
        assert NEWER["io.modelcontextprotocol/protocolVersion"] \
            in self.ask("server/discover")["result"]["supportedVersions"]
        assert len(self.ask("tools/list")["result"]["tools"]) == 9

    def initialize(self) -> dict:
        result = self.ask("initialize", {"protocolVersion": REVISION, "capabilities": {},
                                         "clientInfo": {"name": "compat", "version": "0"}})["result"]
        assert result["protocolVersion"] == REVISION and "resultType" not in result
        self.say('{"jsonrpc":"2.0","method":"notifications/initialized"}')
        return result

    def call(self, tool: str, arguments: dict | None = None, meta: dict | None = None) -> dict:
        answer = self.ask("tools/call", {"name": tool, "arguments": arguments or {},
                                         **({"_meta": meta} if meta else {})})
        assert "result" in answer, answer
        assert "resultType" not in answer["result"]
        return answer["result"]

    def close(self) -> int:
        """Ends the input; the exit code."""
        self.process.stdin.close()
        try:
            return self.process.wait()
        finally:
            self.stop()

    def stop(self) -> None:
        self._deadline.cancel()
        self.process.kill()
        self.process.wait()
        self.process.stdout.close()


def shown(result: dict) -> Completed:
    """A tool's result as text: what the agent reads first, as it stands; then, a line
    each, how the structured content relates to it and what else the result holds."""
    rest = dict(result)
    blocks, structured = rest.pop("content"), rest.pop("structuredContent", None)
    meta, failed = rest.pop("_meta", None), rest.pop("isError")
    assert not rest and len(blocks) <= 1, result
    assert all(block == {"type": "text", "text": block["text"]} for block in blocks), result
    text = blocks[0]["text"] if blocks else None

    def relation() -> str:
        if structured is None:
            return "none"
        written = json.dumps(structured, ensure_ascii=False)
        if written == json.dumps({"result": text}, ensure_ascii=False):
            return "the text as `result`"
        if text is not None and not failed:
            value = json.loads(text)
            if written == json.dumps(value, ensure_ascii=False):
                return "the value of the text"
            if written == json.dumps({"result": value}, ensure_ascii=False):
                return "the value of the text as `result`"
        return written
    return Completed(f"{text}\nstructured: {relation()}\n_meta: {json.dumps(meta)}\n"
                     f"texts: {len(blocks)}\n".encode(), b"", int(failed))


class Servers:
    """One registration served by both implementations, each from its side's store.

    `with Servers(case, harness="codex") as both:` starts both, sets up a session with
    each and, at the end of the block, ends their input: both must exit with 0."""

    newer = False       # whether the client of the Rust server sends no `initialize`

    def __init__(self, case: Case, **how) -> None:
        self.case = case
        self.clients = {side: Client(side, newer=self.newer and side is case.rs, **how)
                        for side in (case.py, case.rs)}

    def __enter__(self) -> Self:
        for client in self.clients.values():
            client.open()
        return self

    def __exit__(self, kind, *_) -> None:
        if kind is None:
            assert [client.close() for client in self.clients.values()] == [0, 0]
        for client in self.clients.values():
            client.stop()

    def same(self, tool: str, arguments: dict | Callable[[Side], dict] | None = None, *,
             meta: dict | None = None, error: bool = False, allow: tuple[str, ...] = ()) -> dict:
        """The same call to both, as one step of the case; both answers must say the same,
        and be a failure if `error` says so and only then. `arguments` may depend on the
        side: an id the server made differs. The Python side's result."""
        results = []

        def call(side: Side) -> Completed:
            given = arguments(side) if callable(arguments) else arguments
            results.append(self.clients[side].call(tool, given, meta))
            return shown(results[-1])
        py, rs = self.case.step(call)
        if tool in WRAPPED and not error:
            allow = (*allow, "fastmcp-meta")
        self.case.assert_same_output(py, rs, tool if tool in OUTPUTS else "plain", allow)
        assert py.code == error, (tool, results[0])
        return results[0]

    def same_at_once(self, tool: str, metas: list[dict]) -> None:
        """`tool` called once for each of `metas`, all sent before an answer is read."""
        both = []
        for client in self.clients.values():
            idents = [client.send("tools/call", {"name": tool, "arguments": {}, "_meta": meta}) for meta in metas]
            answers = [client.plain("tools/call", client.hear()) for _ in metas]
            assert sorted(answer["id"] for answer in answers) == idents
            by_id = {answer["id"]: shown(answer["result"]) for answer in answers}
            both.append([self.case.rendered(client.side, by_id[ident], tool, ("fastmcp-meta",))
                         for ident in idents])
        assert both[0] == both[1]

    def refused(self, tool: str, arguments: dict | Callable[[Side], dict] | None = None,
                **how) -> str:
        """The same call to both, refused by both in the same words: the words."""
        return self.same(tool, arguments, error=True, **how)["content"][0]["text"]
