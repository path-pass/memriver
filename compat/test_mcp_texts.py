"""The sentences an agent gets instead of an answer, byte for byte.

Each is provoked on both sides, and at the end every sentence the Python server has must
have been among them: one that no call can bring about is listed with its reason.
"""

from __future__ import annotations

import sqlite3
from pathlib import Path

import pytest
from memriver import server as python_server

from .harness import Case, seed_store
from .mcp_client import Servers
from .test_mcp_reads import codex, seeded, session

WRITE = {"content": "x", "type": "project"}
NOBODY = "zzzzzzzzzz"       # an id no entry has

pytestmark = pytest.mark.usefixtures("opening")


@pytest.fixture
def case(tmp_path: Path) -> Case:
    return Case(tmp_path, seed=seed_store(tmp_path))


def sql(case: Case, *statements: str) -> None:
    for side in (case.py, case.rs):
        store = sqlite3.connect(side.root / "memriver.db")
        with store:
            for statement in statements:
                store.execute(statement)
        store.close()


def version(memory_id: str, number: int = 1) -> dict:
    return {"memory_id": memory_id, "expected_version": number}


def test_every_sentence_of_the_python_server_is_said_by_both(case: Case) -> None:
    work = case.work
    seen: set[str] = set()

    def refused(both: Servers, tool: str, arguments: dict | None = None, session: str | None = None) -> str:
        """The refusal, the same on both sides with the ids in it: no call here makes one."""
        meta = codex(session) if session else None
        py, rs = (both.clients[side].call(tool, arguments, meta) for side in (case.py, case.rs))
        assert py == rs and py["isError"], (tool, arguments, py, rs)
        seen.add(py["content"][0]["text"])
        return py["content"][0]["text"]

    deploy, rule = seeded(case, description="deploy script location"), seeded(case, type="user")
    odd = seeded(case, description="note 7 about release train")
    for name, cwd, source in (("registered", "proj", "startup"), ("none", "other", "startup"),
                              ("waits", "proj", "resume"), ("lost", "other", "resume"),
                              ("gone", "repo", "startup")):
        session(case, name, work / cwd, source=source)

    with Servers(case, harness="codex", cwd=work) as both:
        for name in ("none", "waits", "lost", "nobody"):
            refused(both, "memory_write", WRITE, name)
        refused(both, "session_register", None, "waits")
        py, rs = (both.clients[side].call("session_register", None, codex("none")) for side in (case.py, case.rs))
        assert py == rs
        seen.add(py["structuredContent"]["note"])
        sql(case, "DELETE FROM projects WHERE name = 'repo with history'")
        refused(both, "memory_write", WRITE, "gone")
        # the directory of the proposed project was replaced by a link to another
        (work / "proj").rename(work / "proj-moved")
        (work / "proj").symlink_to(work / "proj-moved")
        refused(both, "session_confirm", None, "waits")
        # and with that no directory can be matched any more
        with Servers(case, cwd=work / "other") as directory:
            refused(directory, "memory_write", WRITE)
        (work / "proj").unlink()
        (work / "proj-moved").rename(work / "proj")
        sql(case, "DROP TABLE sessions")
        for tool in ("session_confirm", "session_register"):
            refused(both, tool, None, "registered")

    with Servers(case, harness="cursor", cwd=work / "other") as both:
        refused(both, "memory_write", WRITE)
    with Servers(case, harness="cursor", cwd=work / "proj") as both:
        for tool in ("session_search", "session_confirm", "session_register"):
            refused(both, tool)
        for memory_id in (NOBODY, "no id", "a\nb"):
            refused(both, "memory_read", {"memory_id": memory_id})
        refused(both, "memory_update", {**version(rule), "content": "x"})
        refused(both, "memory_update", {**version(deploy, 7), "content": "x"})
        refused(both, "memory_delete", version(deploy, 7))
        refused(both, "memory_write", {**WRITE, "content": ""})
        sql(case, "PRAGMA ignore_check_constraints = ON", f"UPDATE memories SET trust = 'odd' WHERE id = '{odd}'")
        refused(both, "memory_read", {"memory_id": odd})
        refused(both, "memory_update", {**version(odd), "content": "x"})
        refused(both, "memory_delete", version(odd))
        sql(case, "ALTER TABLE changes RENAME TO put_away")
        refused(both, "memory_write", WRITE)
        sql(case, "ALTER TABLE put_away RENAME TO changes", "DELETE FROM projects WHERE name = 'demo proj'")
        refused(both, "memory_write", WRITE)
        sql(case, "PRAGMA user_version = 4")
        refused(both, "memory_write", WRITE)
        for side in (case.py, case.rs):
            store = side.root / "memriver.db"
            store.rename(side.root / "put-away")
            store.write_bytes(b"no database" * 1000)
        refused(both, "memory_index")
        refused(both, "memory_search", {"query": "release"})
        for memory_id in (NOBODY, "no id"):
            refused(both, "memory_read", {"memory_id": memory_id})
            refused(both, "memory_update", {**version(memory_id), "content": "x"})
            refused(both, "memory_delete", version(memory_id))
    # a store of a later memriver: the server starts all the same, and can read nothing of it
    for side in (case.py, case.rs):
        (side.root / "put-away").rename(side.root / "memriver.db")
    sql(case, "PRAGMA user_version = 9")
    with Servers(case, cwd=work / "proj") as both:
        refused(both, "memory_write", WRITE)
        index = both.same("memory_index")["content"][0]["text"]
        assert index.startswith("project: unavailable") and index.endswith("\n(no memories yet)")

    # the last three without an id are never said: what is no id is no entry, in any state
    assert {"no such entry", f"no such entry: {NOBODY}", "could not write entry",
            *(f"could not {operation} entry: {NOBODY}" for operation in ("read", "update", "delete"))} <= seen
    for operation in ("confirm", "register"):
        assert f"could not {operation} this session; ask the user to run memriver doctor" in seen
    conflicts = [text for text in seen if text.startswith(f"entry {deploy} changed since you read it, ")]
    assert len(conflicts) == 2, conflicts       # of an update and of a delete
    sentences = {
        python_server._COULD_NOT_READ_STORE, python_server._UNSUPPORTED_STORE.format(version=4),
        python_server._GLOBAL_READ_ONLY, python_server._SESSION_TOOLS_UNAVAILABLE,
        python_server._NOTHING_TO_REGISTER, *python_server._NO_PROJECT.values(),
        *python_server._SESSION_NO_PROJECT.values(), *python_server._SESSION_REFUSAL.values()}
    assert sentences - seen == {
        # only when a /cd moves the session between two statements of one confirmation
        python_server._SESSION_REFUSAL["candidate-moved"]}
