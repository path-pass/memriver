"""Calls that name their session: Codex in each call's `_meta`, Claude Code by the call id
the PreToolUse hook recorded, else by the environment the server was started with. The
sessions are started, moved and recorded by each side's own hooks.
"""

from __future__ import annotations

import sqlite3
from pathlib import Path

import pytest

from .harness import Case, _checked, seed_store
from .mcp_client import Servers
from .test_hooks import additional_context, hook
from .test_mcp_reads import codex, session

pytestmark = pytest.mark.usefixtures("opening")


@pytest.fixture
def case(tmp_path: Path) -> Case:
    return Case(tmp_path, seed=seed_store(tmp_path))


def header(both: Servers, meta: dict | None) -> str:
    return both.same("memory_index", meta=meta)["content"][0]["text"].splitlines()[0]


def init(case: Case, directory: Path) -> None:
    """The user registers `directory`, on both sides."""
    directory.mkdir(exist_ok=True)
    case.step(lambda side: _checked(side.run(["project", "init", str(directory), "--yes"])))


def sql(case: Case, statement: str) -> None:
    for side in (case.py, case.rs):
        store = sqlite3.connect(side.root / "memriver.db")
        with store:
            store.execute(statement)
        store.close()


def test_codex_names_the_session_in_every_call(case: Case) -> None:
    work = case.work
    here, deep = session(case, "c-proj", work / "proj"), session(case, "c-deep", work / "repo-linked/deep")
    none, pending = session(case, "c-none", work / "other"), session(case, "c-wait", work / "proj", source="resume")
    lost = session(case, "c-lost", work / "other", source="resume")
    write = {"content": "one fact", "type": "project"}
    # the server's own directory is a registered one: no call may fall back to it
    with Servers(case, harness="codex", cwd=work / "proj") as both:
        assert header(both, here).startswith("project: demo proj [")
        assert header(both, deep).startswith("project: repo with history [")
        assert "this session has no project" in header(both, none)
        assert header(both, pending).startswith("project: awaiting confirmation")
        header(both, lost)
        for nobody in (None, {"progressToken": 1}, codex("never-seen"), codex("not an id"), codex(7), codex(None),
                       {"x-codex-turn-metadata": '{"session_id":"c-proj"}'},
                       {"x-codex-turn-metadata": None}, {"claudecode/toolUseId": "call-1"}):
            assert "not registered with memriver" in header(both, nobody)
            assert "not registered with memriver" in both.refused("memory_write", write, meta=nobody)
        both.refused("session_confirm", meta=codex("never-seen"))
        both.refused("session_register")
        for meta in (here, deep):
            both.same("memory_write", write, meta=meta)
            both.same("memory_search", {"query": "fact"}, meta=meta)
        assert "has no project" in both.refused("memory_write", write, meta=none)
        # a session that waits for the user reads global only and writes nothing
        both.same("memory_search", {"query": "release deploy testing"}, meta=pending)
        for meta in (pending, lost):
            both.refused("memory_write", write, meta=meta)
            both.refused("memory_update", {"memory_id": "zzzzzzzzzz", "expected_version": 1, "content": "x"},
                         meta=meta)
            both.refused("memory_delete", {"memory_id": "zzzzzzzzzz", "expected_version": 1}, meta=meta)
            both.same("session_search", meta=meta)
        both.refused("session_register", meta=pending)
        confirmed = both.same("session_confirm", meta=pending)
        assert confirmed["structuredContent"]["header"].startswith("project: demo proj [")
        both.same("session_confirm", meta=pending)
        both.same("memory_write", write, meta=pending)
        # nothing covers the directory of these two, until the user registers it
        for meta in (none, lost):
            assert "nothing was registered" in both.same("session_register", meta=meta)["structuredContent"]["note"]
        init(case, work / "other")
        for meta in (none, lost):
            found = both.same("session_register", meta=meta)["structuredContent"]
            assert found["header"].startswith("project: other [") and "note" not in found
            both.same("memory_write", write, meta=meta)
        # calls that run at once answer each for its own session
        both.same_at_once("memory_index", [here, deep, none, codex("never-seen")] * 5)
        both.same("session_register", meta=here)
        for arguments in ({}, {"query": "c-proj"}, {"limit": 1}, {"query": "nothing holds this"}):
            both.same("session_search", arguments, meta=here)
    case.assert_same_store()


def test_claude_code_is_routed_by_the_recorded_call(case: Case) -> None:
    work = case.work
    other = work / "elsewhere"
    init(case, other)
    for name, cwd, source in (("s1", work / "proj", "startup"), ("s2", other, "clear")):
        session(case, name, cwd, harness="claude-code", source=source)
        for n in range(5):
            hook(case, "user-prompt-submit", "claude-code",
                 {"session_id": name, "prompt": f"{name} asks {n}: 発売 🚆", "cwd": str(cwd)}, cwd)
    for call, name, cwd in (("call-1", "s1", work / "proj"), ("call-2", "s2", other),
                            ("call-cd", "s3", work / "proj")):
        if name == "s3":    # started where no project is; its call comes from one
            session(case, name, work / "other", harness="claude-code")
        hook(case, "pre-tool-use", "claude-code",
             {"session_id": name, "tool_use_id": call, "cwd": str(cwd)}, cwd)

    def by(call: object) -> dict:
        return {"claudecode/toolUseId": call}
    write = {"content": "a fact of its session", "type": "project"}
    with Servers(case, harness="claude-code", cwd=work / "proj",
                 extra_env={"CLAUDE_CODE_SESSION_ID": "s1"}) as both:
        assert header(both, by("call-2")).startswith("project: elsewhere [")
        # an id nobody recorded, one that is no id, none at all: the session of the environment
        for call in (by("call-1"), by("call-unknown"), by("no id"), by(7), None, codex("s2")):
            assert header(both, call).startswith("project: demo proj [")
        both.same("memory_write", write, meta=by("call-2"))
        for call in ("call-2", "call-1"):
            both.same("session_search", meta=by(call))
            both.same("session_search", {"query": "発売"}, meta=by(call))
        both.same("session_search", {"query": "asks", "limit": 1}, meta=by("call-2"))
        # no project where the session started: the one the call came from
        assert "has no project" in header(both, by("call-cd"))
        registered = both.same("session_register", meta=by("call-cd"))
        assert registered["structuredContent"]["header"].startswith("project: demo proj [")
        both.same("memory_write", write, meta=by("call-cd"))
    # the save counts for the session that made it: only the other one is reminded
    said = {name: hook(case, "stop", "claude-code", {"session_id": name, "stop_hook_active": False}, work)[1]
            for name in ("s1", "s2")}
    assert b"memory_write" in said["s1"].stdout and said["s2"].stdout == b""
    with Servers(case, harness="claude-code", cwd=work / "proj") as both:       # nothing in the environment
        assert "not registered with memriver" in header(both, None)
        assert header(both, by("call-2")).startswith("project: elsewhere [")
    case.assert_same_store()


def test_the_hook_and_the_server_name_one_project(case: Case) -> None:
    """The session's row decides, not where the hook or the server starts, and both show
    the same index of it."""
    proj, repo = case.work / "proj", case.work / "repo"
    session(case, "one", proj, harness="claude-code")
    resumed = hook(case, "session-start", "claude-code",
                   {"session_id": "one", "source": "resume", "cwd": str(repo)}, repo)
    injected = [additional_context(done).split("--- memriver index begin ---\n")[1]
                .split("\n--- memriver index end ---")[0] for done in resumed]
    assert injected[0].startswith("project: demo proj [") and injected[0] == injected[1]
    for how in ({"harness": "claude-code", "cwd": repo, "extra_env": {"CLAUDE_CODE_SESSION_ID": "one"}},
                {"harness": "kiro", "cwd": proj}):
        with Servers(case, **how) as both:
            shown = [both.clients[side].call("memory_index")["content"][0]["text"] for side in (case.py, case.rs)]
            assert shown == injected
    case.assert_same_store()


def test_what_a_session_is_told_when_its_project_went_away(case: Case) -> None:
    work = case.work
    gone_dir, moved_dir = work / "gone", work / "moved"
    for directory in (gone_dir, moved_dir):
        init(case, directory)
    gone, moved = session(case, "c-gone", gone_dir), session(case, "c-moved", moved_dir, source="resume")
    write = {"content": "x", "type": "project"}
    with Servers(case, harness="codex", cwd=work / "proj") as both:
        header(both, gone)
        sql(case, "DELETE FROM projects WHERE name = 'gone'")
        assert "no longer exists" in header(both, gone)
        assert "no longer exists" in both.refused("memory_write", write, meta=gone)
        both.same("session_register", meta=gone)
        moved_dir.rename(work / "moved-away")
        moved_dir.symlink_to(work / "moved-away")
        assert "changed since memriver proposed it" in both.refused("session_confirm", meta=moved)
        assert header(both, moved).startswith("project: awaiting confirmation")
    case.assert_same_store()
