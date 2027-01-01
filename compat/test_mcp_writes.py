"""What an agent writes through the MCP server: the same answers and the same store, and
the Python implementation reads, explains and undoes what the Rust server wrote.
"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from .harness import PY, Case, Side, _checked, run, seed_store, snapshot
from .mcp_client import Servers
from .test_mcp_reads import seeded

pytestmark = pytest.mark.usefixtures("opening")


@pytest.fixture
def case(tmp_path: Path) -> Case:
    return Case(tmp_path, seed=seed_store(tmp_path))


# no secret: the shape of one, made up
TOKEN = "ghp_" + "0aB1cD2eF3gH4iJ5kL6mN7oP8qR9sT0uV1wX"


def test_the_writes_of_one_directory(case: Case) -> None:
    deploy = seeded(case, description="deploy script location")
    everyone = seeded(case, type="user")

    def made(both: Servers, arguments: dict):
        """One `memory_write`; how each side names the entry it made."""
        name = both.case.py.names["memory", both.same("memory_write", arguments)["structuredContent"]["id"]]
        return lambda side, **more: {"memory_id": side.raw(name), **more}

    # what only a human or a dream sets, and an agent's update keeps
    case.step(lambda side: side.api("""
services.memory.apply([Create(project_id("demo proj"), "project", "marked", "a fact", level=1, tags=("tools",))],
                      changed_by="human")
"""))

    def marked(side: Side) -> str:
        return next(row["id"] for row in snapshot(side.root).tables["memories"] if row["description"] == "marked")

    with Servers(case, harness="kiro", cwd=case.work / "proj") as both:
        both.same("memory_read", lambda side: {"memory_id": marked(side)})
        both.same("memory_update", lambda side: {"memory_id": marked(side), "expected_version": 1,
                                                 "content": "a fact, reworded"})
        plain = made(both, {"content": "The build runs in a container.", "type": "project"})
        full = made(both, {"content": "Ｆｕｌｌ 中文 \"quotes\" \\ tab\t and\nlines 🚀\u2028end", "type": "user",
                           "sync": False, "description": "every argument, 全部"})
        made(both, {"content": "  blank around, kept or not  ", "type": "feedback", "description": "  cue  "})
        made(both, {"content": "https://example.com/wiki", "type": "reference", "sync": True})
        made(both, {"content": "The build runs in a container.", "type": "feedback"})   # the same text again
        made(both, {"content": "x", "type": "project", "description": "d" * 5_000})
        made(both, {"content": "a NUL \0 in it", "type": "project", "description": "here \0 too"})
        for arguments in (
                {"content": "", "type": "user"}, {"content": " \n\t ", "type": "user"},
                {"content": f"the token is {TOKEN}", "type": "project"},
                {"content": "x", "type": "project", "description": f"has {TOKEN}"},
                {"content": "x" * 200_000, "type": "project"}):
            assert TOKEN not in both.refused("memory_write", arguments)

        def update(entry, version: int, content: str, **more):
            return lambda side: entry(side, expected_version=version, content=content, **more)
        both.same("memory_update", update(plain, 1, "The build runs in two containers."))
        both.same("memory_update", update(plain, 2, "Three containers.", description="how the build runs"))
        both.same("memory_update", update(plain, 3, "Three containers.", description=""))
        both.same("memory_update", update(plain, 4, "Four.", description=None))
        assert "changed since you read it" in both.refused("memory_update", update(plain, 1, "late"))
        for content in ("", f"now {TOKEN}"):
            both.refused("memory_update", update(full, 1, content))
        both.refused("memory_update", update(full, 1, "x", description=f"now {TOKEN}"))
        for memory_id in ("zzzzzzzzzz", "no id"):
            some = {"memory_id": memory_id, "expected_version": 1}
            assert both.refused("memory_update", {**some, "content": "x"}).startswith("no such entry")
            assert both.refused("memory_delete", some).startswith("no such entry")
        some = {"memory_id": everyone, "expected_version": 1}
        both.refused("memory_update", {**some, "content": "x"})
        assert both.refused("memory_delete", some).startswith("global memories are read-only")
        both.same("memory_update", {"memory_id": deploy, "expected_version": 1, "content": "tools/new.sh"})
        assert "changed since you read it" in both.refused(
            "memory_delete", {"memory_id": deploy, "expected_version": 1})
        both.same("memory_delete", {"memory_id": deploy, "expected_version": 2})
        both.same("memory_delete", lambda side: full(side, expected_version=1))
        # a deleted entry is like one that never was
        for tool, more in (("memory_read", {}), ("memory_delete", {"expected_version": 2}),
                           ("memory_update", {"expected_version": 2, "content": "x"})):
            assert both.refused(tool, lambda side, more=more: full(side, **more)).startswith("no such entry: ")
        both.same("memory_read", plain)
        both.same("memory_index")
        both.same("memory_search", {"query": "container"})
    case.assert_same_store()
    _python_reads_what_rust_wrote(case, plain(case.rs)["memory_id"], deploy)


def _python_reads_what_rust_wrote(case: Case, plain: str, deleted: str) -> None:
    def python(side: Side, *args: str):
        return run(PY, list(args), home=case.home, root=side.root, cwd=case.work / "proj")
    reports = []
    for side in (case.py, case.rs):
        done = python(side, "doctor", "--json")
        report = json.loads(done.stdout)
        # which bodies resemble each other depends on the order of the ids, which are random
        report["findings"] = [found for found in report["findings"] if found["kind"] != "near-duplicate"]
        reports.append((done.code, done.stderr, report))
    assert reports[0] == reports[1] and reports[1][2]["findings"] == [], reports
    names = {side: {"plain": side.raw(case.rs.names["memory", plain]), "deleted": deleted}
             for side in (case.py, case.rs)}
    for which, changes in (("plain", 5), ("deleted", 2)):
        py, rs = case.step(lambda side, which=which: _checked(python(side, "history", names[side][which])))
        case.assert_same_output(py, rs, "history")
        assert rs.stdout.count(b"(kiro)") == changes, rs
    # the newest change to the deleted entry is undone: it is there again, on both sides
    def undo(side: Side):
        changes = {row["change_id"]: row for row in snapshot(side.root).tables["changes"]}
        step = [step for step in snapshot(side.root).tables["change_steps"]
                if step["memory_id"] == deleted and step["op"] == "soft_delete"]
        assert len(step) == 1 and changes[step[0]["change_id"]]["changed_via"] == "kiro"
        return _checked(python(side, "undo", step[0]["change_id"], "--yes"))
    py, rs = case.step(undo)
    case.assert_same_output(py, rs, "undo")
    case.assert_same_store()
    with Servers(case, cwd=case.work / "proj") as both:
        read = both.same("memory_read", {"memory_id": deleted})
        assert read["structuredContent"]["body"] == "tools/new.sh"


def test_the_settings_of_the_store_rule_the_server(case: Case) -> None:
    for side in (case.py, case.rs):
        (side.root / "settings.toml").write_text(
            "max_body_chars = 10\nindex_budget_lines = 2\nsearch_limit_default = 2\nsearch_limit_max = 3\n")
    with Servers(case, cwd=case.work / "proj") as both:
        assert "too large" in both.refused("memory_write", {"content": "x" * 11, "type": "user"})
        both.same("memory_write", {"content": "x" * 10, "type": "user"})
        assert "more entries omitted" in both.same("memory_index")["content"][0]["text"]
        for limit, hits in ((None, 2), (1, 1), (50, 3)):
            found = both.same("memory_search", {"query": "release", "limit": limit})
            assert len(found["structuredContent"]["result"]) == hits
    case.assert_same_store()


def test_each_registration_is_named_in_what_it_wrote(case: Case) -> None:
    for harness in (None, "cursor"):
        with Servers(case, harness=harness, cwd=case.work / "proj") as both:
            both.same("memory_write", {"content": f"through {harness}", "type": "project"})
    case.assert_same_store()
    rows = snapshot(case.rs.root).tables
    assert {row["source_harness"] for row in rows["memories"] if row["body"].startswith("through ")} \
        == {"unknown", "cursor"}
    assert [row["changed_by"] for row in rows["changes"]][-2:] == ["mcp", "mcp"]
