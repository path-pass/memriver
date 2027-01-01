"""Both implementations at work on one store at the same time.

The one place where the two sides of a case share a store: what one does must be seen
and survived by the other, so neither side can be replayed from a recording.
"""

from __future__ import annotations

import hashlib
import json
import sqlite3
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path

import pytest

from .harness import PY_API, Case, Side, _checked, start
from .mcp_client import Client

pytestmark = getattr(pytest.mark, "live-mixed")

SERVERS = 4         # of each implementation
ROUNDS = 20         # each server writes once and searches once in every round


@pytest.fixture
def case(tmp_path: Path) -> Case:
    """One store for both sides, with one project."""
    case = Case(tmp_path)
    case.rs.root = case.py.root
    (case.work / "proj").mkdir()
    # global as well: without it the store counts as not set up
    case.py.api("services.project.ensure_global(); "
                "services.project.init_project('proj', services.project.plan_root(str(WORK / 'proj')))")
    return case


def _word(writer: int, turn: int) -> str:
    """A word of its own for every entry: no two bodies are alike, and a search finds one."""
    return hashlib.sha256(f"{writer} {turn}".encode()).hexdigest()[:20]


def _rows(case: Case, statement: str) -> list[tuple]:
    with closing(sqlite3.connect(case.py.root / "memriver.db")) as conn:
        return conn.execute(statement).fetchall()


def test_python_and_rust_servers_write_one_store(case: Case) -> None:
    sides = [case.py, case.rs] * SERVERS
    clients = [Client(side, harness=harness, cwd=case.work / "proj")
               for side, harness in zip(sides, ["cursor", "kiro"] * SERVERS)]
    # every round begins for all at once: eight want the store's lock together each time,
    # and both implementations write in every round, however fast either of them is
    together = threading.Barrier(len(clients))

    def work(writer: int) -> list[str]:
        client, written = clients[writer], []
        try:
            client.initialize()
            for turn in range(ROUNDS):
                together.wait()
                word = _word(writer, turn)
                wrote = client.call("memory_write", {"content": f"メモ {word}", "type": "project"})
                assert not wrote["isError"], (writer, turn, wrote)
                written.append(json.loads(wrote["content"][0]["text"])["id"])
                found = client.call("memory_search", {"query": word})
                assert not found["isError"], (writer, turn, found)
                hits = json.loads(found["content"][0]["text"])
                assert [hit["id"] for hit in hits] == written[-1:], (writer, turn, hits)
            assert client.close() == 0
        except BaseException:
            together.abort()        # the others would wait for this one
            raise
        finally:
            client.stop()
        return written

    with ThreadPoolExecutor(len(clients)) as pool:
        done = [pool.submit(work, writer) for writer in range(len(clients))]
    failed = [error for error in (one.exception() for one in done) if error]
    # a broken barrier is what the others saw of the one that failed
    for error in sorted(failed, key=lambda error: isinstance(error, threading.BrokenBarrierError)):
        raise error
    bodies = {ident: f"メモ {_word(writer, turn)}" for writer, one in enumerate(done)
              for turn, ident in enumerate(one.result())}
    assert len(bodies) == len(clients) * ROUNDS

    assert _rows(case, "PRAGMA integrity_check") == [("ok",)]
    assert dict(_rows(case, "SELECT id, body FROM memories")) == bodies
    assert sorted(_rows(case, "SELECT changed_via, count(*) FROM changes GROUP BY changed_via")) == [
        ("cursor", SERVERS * ROUNDS), ("kiro", SERVERS * ROUNDS)]
    # Python's doctor decodes every row, the history included
    report = json.loads(_checked(case.py.run(["doctor", "--json"])).stdout)
    assert (report["state"], report["findings"]) == ("healthy", []), report
    _every_row_is_read_by_both(case, bodies)


def _every_row_is_read_by_both(case: Case, bodies: dict[str, str]) -> None:
    def exported(side: Side, name: str) -> dict[str, bytes]:
        where = case.work / name
        _checked(side.run(["export", str(where)]))
        return {str(path.relative_to(where)): path.read_bytes()
                for path in where.rglob("*") if path.is_file()}
    py, rs = exported(case.py, "by-python"), exported(case.rs, "by-rust")
    assert py == rs and len([name for name in py if Path(name).stem in bodies]) == len(bodies)
    # the one command of the Rust side that decodes the rows of the history
    with ThreadPoolExecutor(SERVERS) as pool:
        for ident, done in zip(bodies, pool.map(
                lambda ident: _checked(case.rs.run(["history", ident, "--show", "1"])), bodies)):
            assert bodies[ident].encode() in done.stdout, (ident, done)


def test_rust_reader_recovers_a_hot_journal(case: Case) -> None:
    database = case.py.root / "memriver.db"
    case.py.api("services.memory.apply([Create(project_id('proj'), 'project', 'kept', 'as it was')], "
                "changed_by='compat')")
    committed, shown = database.read_bytes(), _checked(case.rs.run(["list"]))
    # a Python writer in the middle of a transaction: a tiny page cache has sent its
    # uncommitted pages to the file; it says so and is killed
    with (case.work / "stderr").open("wb") as stderr:
        writer = start(PY_API, ["""
from memriver_core.repository.sqlite.database import Database
with Database(ROOT, busy_timeout_ms=5000).write() as conn:
    conn.execute("PRAGMA cache_size = 1")
    conn.execute("UPDATE memories SET body = 'lost', description = ?", ("x" * 400_000,))
    print("written", flush=True)
    sys.stdin.read()
"""], home=case.home, root=case.py.root, cwd=case.work, stderr=stderr)
    try:
        assert writer.stdout.readline() == b"written\n", (case.work / "stderr").read_text()
    finally:
        writer.kill()
        writer.communicate()
    journal = database.with_name("memriver.db-journal")
    assert journal.stat().st_size and len(database.read_bytes()) > 400_000
    # the next to come is a Rust reader: the last commit is what it sees and leaves
    assert _checked(case.rs.run(["list"])) == shown and b"kept" in shown.stdout
    assert database.read_bytes() == committed and not journal.exists()
    assert json.loads(_checked(case.py.run(["doctor", "--json"])).stdout)["state"] == "healthy"
