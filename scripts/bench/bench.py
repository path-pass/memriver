"""The numbers of the release binary: every hook, a cold write, warm calls, and memory.

    cargo build --release
    uv run python scripts/bench/bench.py [--runs N] [--out FILE]

macOS only, and never run in CI. Everything is driven as a harness does it -- `memriver
hook ...` and `memriver serve` -- in a temporary home with a store of two projects of 200
memories each and 30 global ones. Times are wall clock, from before the process is started
to its collected end. A case is N runs (200 unless told otherwise); its p95 is the sorted
sample at 95 %. The memory part sends ten writes for each run, so 2,000. MB is 2^20 bytes.
`n rules` beside a prompt: so many of the policy's rules have a keyword in it, and each of
them is compiled for it.

A run proves itself or says NOT VALID:
- every call is checked for what it must answer, and the rows it must have left are looked
  at afterwards; one call that fails ends the run;
- before memory is measured, the measuring is: a probe maps 40 MB and gives them back, and
  both instruments must see that;
- everything else on the machine together may use a tenth of its cores (IDLE), in the
  seconds before the run and over each part of it; on a busier machine nothing counts;
- only 200 runs of a case are the workload of the gate: with any other number the script
  only shows that it works.

Exit code: 0 valid and within every limit, 1 valid and a limit missed, 2 not valid --
whatever went wrong.
"""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import math
import os
import platform
import re
import resource
import shutil
import sqlite3
import sys
import time
import traceback
from collections import Counter
from collections.abc import Callable, Iterator
from contextlib import closing, contextmanager
from dataclasses import dataclass
from pathlib import Path


def _not_valid(*error) -> None:
    """Python ends with 1 after an error nobody caught, and here 1 is a limit missed."""
    try:
        traceback.print_exception(*error)
        print("NOT VALID: an error, see above")
    finally:
        raise SystemExit(2)


sys.excepthook = _not_valid
if not __debug__:
    raise RuntimeError("every check of this script is an assertion, and this Python leaves them out")
sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from compat import conftest, harness
from compat.harness import PY, PY_API, RS, Case, Side, _checked, _repository, run, start
from compat.mcp_client import Client

FULL = 200                      # runs per case of a run that counts
IDLE = 0.1                      # of the cores, for everything that is not this benchmark
HOOK_MS, COLD_MS, WARM_MS = 20, 60, 20
MB = 1 << 20
PEAK_MB, D3_PEAK_MB, D3_SETTLED_MB = 30, 15, 12
HARNESSES = ("claude-code", "codex")
PROSE_BYTES = 16 * 1024
DENSE_KB = (1, 4, 16, 64)       # memriver looks at no more of a prompt than 64 KB
# What the gate is, fixed before its numbers were seen. Gated: every case with a limit --
# a prompt there is one of the mixed texts (about 200 characters, a rule's keyword added on
# purpose in two of three; how many touch a rule is printed), or 16 KB of ordinary prose: 16,384 characters of English or 5,529 of Chinese,
# written for this and not cleaned of keywords. Reported only: the repositories whose
# configuration is left to git, and prompts dense with keywords.
DENSE = """  The `dense` prompts are no ordinary text: every few lines name another service the scanner has a
  rule for, and every such rule is compiled. They are not gated, and "under 20 ms" is not true of them all."""
# a repository whose configuration is left to git: what is added to it
SHAPES = {"core.worktree": "[core]\n\tworktree = {repo}\n", "include": "[include]\n\tpath = more\n",
          "format version 99": "[core]\n\trepositoryformatversion = 99\n"}
PARAGRAPHS = (
    "Prefers tabs over spaces in Go files and two spaces in YAML; the linter config in the repository root is the source of truth and should not be overridden per directory.",
    "The staging cluster is rebuilt every Monday morning. Long-running experiments should be scheduled from Tuesday on, and anything that must survive a rebuild belongs in the shared bucket.",
    "When reviewing database migrations, check that every new column has a default or is nullable, that the migration is reversible, and that the backfill runs in batches.",
    "Release notes are written for operators: what changed, what to do before upgrading, what to watch afterwards. Internal refactoring is left out unless it changes behaviour.",
    "The user asked to keep answers short and to give the conclusion first, then the evidence, and to verify claims against the code or the documentation before stating them.",
    "Meeting notes from the design review: the cache will be bounded, measured before it is tuned, and the simplest mechanism that meets the target will be chosen.",
)
PROBE = """
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
int main(void) {
    size_t size = 40 << 20;
    char *at = mmap(0, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (at == MAP_FAILED) return 1;
    memset(at, 1, size);
    puts("held"); fflush(stdout); getchar();
    munmap(at, size);
    puts("given back"); fflush(stdout); getchar();
    return 0;
}
"""
SEED = """
texts = json.load(sys.stdin)
project = services.project
ids = [project.ensure_global()] + [
    project.init_project(name, project.plan_root(str(WORK / name))).id for name in ("plain", "repo")]
for project_id in ids[1:]:
    services.memory.apply([Create(project_id, "project", f"note {n}: {text[:60]}", text)
                           for n, text in enumerate(texts[:200])], changed_by="bench")
# as many rules as there may be, as long as they may be; ten with a tag; ten with neither
services.memory.apply([Create(ids[0], "feedback", f"global {n}: {text[:60]}", text[:200], level=(1, 2, None)[n % 3],
                              tags=(f"topic-{n % 4}",) if n % 3 == 1 else ())
                       for n, text in enumerate(texts[200:230])], changed_by="bench")
from memriver_core.models import SessionKey
session = services.session
for name in ("claude-code", "codex"):
    key, where = SessionKey(name, "r-0"), {"entry_dir": str(WORK / "plain"), "transcript_path": "/t/a/session.jsonl"}
    session.start_session(key, source="startup", **where)
    for text in texts[:5]:
        session.observe_prompt(key, prompt=text, **where)
session.start_session(SessionKey("codex", "p-0"), source="resume", entry_dir=str(WORK / "plain"), transcript_path=None)
session.start_session(SessionKey("codex", "l-0"), source="startup", entry_dir=str(WORK / "late"), transcript_path=None)
project.init_project("late", project.plan_root(str(WORK / "late")))
"""


def _keywords() -> list[tuple[str, ...]]:
    """Of each rule that has any, in the order of the rules."""
    from memriver_core.content_policy.secret_scanner import _RULES
    return [rule[-1] for rule in _RULES if rule[-1]]


def rules_compiled(text: str) -> int:
    """How many of the rules a text makes the scanner compile."""
    return sum(any(word in text.lower() for word in words) for words in _keywords())


def prose(language: str) -> str:
    text = Path(__file__).with_name(f"prose-{language}.txt").read_bytes()
    assert len(text) >= PROSE_BYTES
    return text[:PROSE_BYTES].decode(errors="ignore")       # no character is cut in two


def mixed_texts(count: int) -> list[str]:
    """A third prose alone, a third with the keyword of one rule -- each rule in turn -- and
    a third with one of the ten commonest: none of them is refused. Half of the
    prose alone touches one too: `asked` holds `sk`."""
    keywords = _keywords()
    common = [word for word, _ in Counter(word for rule in keywords for word in rule).most_common(10)]
    ends = (lambda n: f"\nThe {keywords[n // 3 % len(keywords)][0]} integration is described in the runbook, entry {n}.",
            lambda n: f" Note {n}.",
            lambda n: f"\nSee the {common[n // 3 % 10]} section, item {n}.")
    return [PARAGRAPHS[n % 6] + ends[n % 3](n) for n in range(count)]


# ---------------------------------------------------------------- the machine

_libc = ctypes.CDLL(None)


def _others_cpu() -> tuple[float, float]:
    """The time, and the seconds of CPU time used so far by everything but this process and
    its ended children. The system renews its counters about once a second: this waits."""
    def ticks() -> list[int]:
        found, count = (ctypes.c_uint32 * 4)(), ctypes.c_uint32(4)  # user, system, idle, nice
        assert _libc.host_statistics(_libc.mach_host_self(), 3, found, ctypes.byref(count)) == 0
        return list(found)
    old = ticks()
    while (now := ticks()) == old:
        time.sleep(0.005)
    own = [resource.getrusage(who) for who in (resource.RUSAGE_SELF, resource.RUSAGE_CHILDREN)]
    return time.monotonic(), ((now[0] + now[1] + now[3]) / os.sysconf("SC_CLK_TCK")
                              - sum(used.ru_utime + used.ru_stime for used in own))


def footprint(pid: int) -> int:
    """The physical footprint of a process now, in bytes: what `footprint` shows."""
    info = (ctypes.c_uint64 * 64)()
    assert _libc.proc_pid_rusage(pid, 4, info) == 0                 # RUSAGE_INFO_V4
    return info[9]                                                  # ri_phys_footprint


def _only_child(pid: int) -> int:
    found = (ctypes.c_int * 8)()
    assert _libc.proc_listchildpids(pid, found, ctypes.sizeof(found)) == 1
    return found[0]


class Report:
    def __init__(self, runs: int) -> None:
        self.runs, self.build, self.cases, self.parts, self.memory = runs, "", [], [], {}
        self.invalid = [] if runs == FULL else [f"{runs} runs of a case, not {FULL}"]

    @contextmanager
    def part(self, name: str) -> Iterator[None]:
        """Watches what the rest of the machine does meanwhile."""
        load, (began, before) = os.getloadavg(), _others_cpu()
        yield
        ended, after = _others_cpu()
        took, cores = ended - began, (after - before) / (ended - began)
        self.parts.append({"part": name, "seconds": took, "load_before": load,
                           "load_after": os.getloadavg(), "others_cores": cores})
        print(f"[{name}] {took:.1f} s; load {load[0]:.1f} before, {os.getloadavg()[0]:.1f} after; "
              f"others used {cores:.2f} of {os.cpu_count()} cores", flush=True)
        if cores > IDLE * os.cpu_count():
            self.invalid.append(f"the machine was busy: {name}")

    def case(self, name: str, seconds: list[float], limit: int | None) -> None:
        took = sorted(one * 1000 for one in seconds)
        p50, p95 = (took[math.ceil(at * len(took)) - 1] for at in (0.5, 0.95))
        self.cases.append({"case": name, "ok": len(took), "p50_ms": p50, "p95_ms": p95,
                           "limit_ms": limit, "samples_ms": [one * 1000 for one in seconds]})
        held = "not gated" if limit is None else f"limit {limit}: " + ("held" if p95 <= limit else "MISSED")
        print(f"  {name:84} {len(took):4} ok  p50 {p50:6.2f}  p95 {p95:6.2f}  max {took[-1]:6.2f} ms  {held}")


# ---------------------------------------------------------------- the store


def preview(prompt: str) -> str:
    """What is recorded of a prompt: the start of its one line. No proof that all was read."""
    from memriver_core.models import single_line
    from memriver_core.settings import SESSION_PROMPT_CHARS
    return single_line(prompt)[:SESSION_PROMPT_CHARS]


@dataclass
class Hook:
    harness: str
    event: str
    which: str
    session: str            # the letter of its sessions
    cwd: Path
    payload: Callable[[int], dict]      # of the nth run, beside what every payload holds
    says: bytes             # in its stdout; empty: it must say nothing
    left: str | None        # true of each session's row afterwards; None: there is no row

    @property
    def name(self) -> str:
        return f"{self.harness} {self.event}: {self.which}"


class Bench:
    def __init__(self, tmp: Path, report: Report) -> None:
        self.report, self.runs, self.copies = report, report.runs, 0
        self.texts = mixed_texts(10 * self.runs)
        self.sandbox = Case(tmp)        # its home and its directories; the stores are copies
        self.work, self.seed = self.sandbox.work, tmp / "seed"
        above = [str(up) for up in self.work.parents if os.path.lexists(up / ".git")]
        assert not above, f"no directory here is a plain one: a repository around it, {above}"
        where = {"home": self.sandbox.home, "root": self.seed, "cwd": self.work}
        for name in ("plain", "late"):
            (self.work / name).mkdir()
        _repository(self.work / "repo", "trunk",
                    [{"path": str(self.work / "linked"), "branch": "feature/x"}], **where)
        (self.work / "repo/.git/more").write_text("[core]\n\tbare = false\n")
        _checked(run(PY_API, [SEED], stdin=json.dumps(mixed_texts(230)), **where))
        # `r-`: registered, five prompts unsaved; `p-`: waits for the user; `l-`: started
        # where a project came later. One of each for every run, copied from the first
        with closing(sqlite3.connect(self.seed / "memriver.db")) as conn, conn:
            rest = ", ".join(column[1] for column in conn.execute("PRAGMA table_info(sessions)")
                             if column[1] != "session_id")
            conn.executemany(f"INSERT INTO sessions (session_id, {rest}) SELECT substr(session_id, 1, 2) || ?, "
                             f"{rest} FROM sessions WHERE session_id LIKE '_-0'", [(n,) for n in range(1, self.runs)])
            self.seeded = conn.execute("SELECT max(last_active_at) FROM sessions").fetchone()[0]
        # the first start of a new binary is checked by the system: not in any sample
        version = _checked(run(RS, ["--version"], **where)).stdout.decode().strip()
        report.build = (f"memriver {version}, sha256 {hashlib.sha256(Path(RS[0]).read_bytes()).hexdigest()[:16]}, "
                        f"macOS {platform.mac_ver()[0]} on {os.cpu_count()} cores")
        touched = [rules_compiled(text) > 0 for text in self.texts]
        print(f"{report.build}\nA rule is touched by {sum(touched[:self.runs])} of the {self.runs} mixed prompts and "
              f"{sum(touched)} of the {len(touched)} texts written")

    def side(self, impl: list[str] = RS) -> Side:
        """The binary with a store of its own, as the seed left it."""
        self.copies += 1
        side = Side(self.sandbox, impl, self.seed.with_name(f"store-{self.copies}"))
        shutil.copytree(self.seed, side.root)
        return side

    @staticmethod
    def count(side: Side, what: str) -> int:
        with closing(sqlite3.connect(side.root / "memriver.db")) as conn:
            return conn.execute(f"SELECT count(*) FROM {what}").fetchone()[0]

    # ------------------------------------------------------------ hooks

    def hooks(self, cases: list[Hook], limit: int | None, impl: list[str] = RS, runs: int | None = None) -> None:
        """One run of every case in turn, so that whatever disturbs the machine hits all."""
        sides, took, runs = [self.side(impl) for _ in cases], [[] for _ in cases], runs or self.runs
        for n in range(runs):
            for case, side, times in zip(cases, sides, took):
                stdin = json.dumps({"session_id": f"{case.session}-{n}", "cwd": str(case.cwd),
                                    "transcript_path": "/t/a/session.jsonl", **case.payload(n)}, ensure_ascii=False)
                began = time.perf_counter()
                done = side.run(["hook", case.event, "--harness", case.harness], cwd=case.cwd, stdin=stdin)
                times.append(time.perf_counter() - began)
                assert (done.code, done.stderr) == (0, b""), (case.name, n, done)
                assert case.says in done.stdout and bool(case.says) == bool(done.stdout), (case.name, n, done)
        for case, side, times in zip(cases, sides, took):
            left = self.count(side, f"sessions AS s WHERE harness = '{case.harness}' "
                                    f"AND session_id LIKE '{case.session}-%' AND {case.left or 1}")
            assert left == (runs if case.left else 0), f"{case.name}: {left} of {runs} runs did their work"
            if case.left and case.event == "user-prompt-submit":
                with closing(sqlite3.connect(side.root / "memriver.db")) as conn:
                    kept = dict(conn.execute("SELECT session_id, json_extract(recent_prompts, '$[#-1].text') "
                                             "FROM sessions WHERE harness = ?", (case.harness,)))
                other = [n for n in range(runs) if kept[f"{case.session}-{n}"] != preview(case.payload(n)["prompt"])]
                assert not other, f"{case.name}: another prompt was recorded in the runs {other}"
            self.report.case(("Python: " if impl == PY else "") + case.name, times, limit)

    def new_session(self, name: str, where: str, cwd: Path) -> list[Hook]:
        """The two events that find the project of a session never seen."""
        # git refuses a format it does not know: then no session is recorded
        lost = where == "format version 99"
        return [Hook(name, "session-start", f"new, {where}", "n", cwd, lambda n: {"source": "startup"},
                     b"memriver index begin", None if lost else "status = 'registered' AND project_id IS NOT NULL"),
                Hook(name, "user-prompt-submit", f"new, {where}", "n", cwd, lambda n: {"prompt": self.texts[n]},
                     b"" if lost else b"not registered yet",
                     None if lost else "status = 'pending' AND candidate_id IS NOT NULL AND prompt_count = 1")]

    def prompt(self, name: str, what: str, text: str) -> Hook:
        """The same prompt in a registered session each time."""
        which = f"{what} ({len(text)} characters, {rules_compiled(text)} rules)"
        return Hook(name, "user-prompt-submit", which, "r", self.work / "plain", lambda n: {"prompt": text}, b"", "prompt_count = 6")

    def registered(self, name: str) -> list[Hook]:
        def case(event: str, payload: Callable[[int], dict], says: bytes, left: str) -> Hook:
            return Hook(name, event, "registered", "r", self.work / "plain", payload, says, left)
        # Codex names the session in the call itself: there the hook has nothing to do
        called = "NOT EXISTS (SELECT * FROM tool_calls)" if name == "codex" else \
            "(SELECT group_concat(harness || ' ' || call_id) FROM tool_calls AS t WHERE t.session_id = s.session_id) " \
            "= 'claude-code call-' || substr(s.session_id, 3)"
        return [
            case("session-start", lambda n: {"source": "resume"}, b"memriver index begin",
                 f"last_active_at > '{self.seeded}'"),
            case("user-prompt-submit", lambda n: {"prompt": self.texts[n]}, b"", "prompt_count = 6"),
            case("stop", lambda n: {"stop_hook_active": False}, b'"decision": "block"',
                 "last_nudge_prompt_count = 5"),
            case("session-end", lambda n: {}, b"", "ended_at IS NOT NULL"),
            case("pre-tool-use", lambda n: {"tool_use_id": f"call-{n}"}, b"", called)]

    def all_hooks(self) -> None:
        plain, repo = self.work / "plain", self.work / "repo"
        with self.report.part("hooks"):
            self.hooks([case for name in HARNESSES for case in (
                *self.registered(name), *self.new_session(name, "plain directory", plain),
                *self.new_session(name, "main working tree", repo),
                *self.new_session(name, "linked worktree", self.work / "linked"),
                self.prompt(name, "16 KB of English prose", prose("en")),
                self.prompt(name, "16 KB of Chinese prose", prose("zh")))], HOOK_MS)
        config = repo / ".git/config"
        ordinary = config.read_text()
        with self.report.part("hooks, reported only"):
            for shape, lines in SHAPES.items():
                config.write_text(ordinary + lines.format(repo=repo))
                self.hooks([case for name in HARNESSES for case in self.new_session(name, shape, repo)], None)
            config.write_text(ordinary)
            joined = "\n".join(mixed_texts(400))
            dense = {size: joined[:size * 1024] for size in DENSE_KB}
            self.hooks([self.prompt(name, f"dense, {size} KB", text) for name in HARNESSES
                        for size, text in dense.items()], None)
            self.hooks([self.prompt("claude-code", f"dense, {size} KB", dense[size]) for size in (16, 64)],
                       None, PY, min(self.runs, 10))
            print(DENSE)
            side, times = self.side(), []
            for _ in range(self.runs):
                began = time.perf_counter()
                _checked(side.run(["--version"]))
                times.append(time.perf_counter() - began)
            self.report.case("memriver --version: the cost of a process", times, None)

    # ------------------------------------------------------------ the server

    def cold_write(self) -> None:
        side = self.side()
        before = self.count(side, "memories")
        # the second is how Codex and Claude Code open a connection: reported beside the gate
        for newer, case, limit in [(False, "serve, one memory_write, exit", COLD_MS),
                                   (True, "the same with server/discover and tools/list", None)]:
            times = []
            with self.report.part(f"cold write, {'discover' if newer else 'initialize'}"):
                for n in range(self.runs):
                    began = time.perf_counter()
                    client = Client(side, harness="cursor", cwd=self.work / "plain", newer=newer)
                    client.open()
                    wrote = client.call("memory_write", {"content": self.texts[n], "type": "project"})
                    code = client.close()
                    times.append(time.perf_counter() - began)
                    assert (wrote["isError"], code) == (False, 0), (n, wrote, code)
            self.report.case(case, times, limit)
        assert self.count(side, "memories") == before + 2 * self.runs

    def warm_calls(self) -> None:
        side, times = self.side(), {}
        before = self.count(side, "changes")
        with self.report.part("warm calls"):
            client = Client(side, harness="codex", cwd=self.work / "plain")
            client.initialize()

            def call(tool: str, session: str, **arguments) -> dict:
                meta = {"x-codex-turn-metadata": {"session_id": session}}
                began = time.perf_counter()
                result = client.call(tool, arguments, meta)
                times.setdefault(tool, []).append(time.perf_counter() - began)
                assert not result["isError"], (tool, session, result)
                return result["structuredContent"]
            for n in range(self.runs):
                made = call("memory_write", "r-0", content=self.texts[n], type="project", description=f"made {n}")
                assert call("memory_read", "r-0", memory_id=made["id"])["body"] == self.texts[n]
                call("memory_update", "r-0", memory_id=made["id"], expected_version=1, content=self.texts[-1 - n])
                assert call("memory_search", "r-0", query="staging cluster")["result"]
                assert f"made {n}" in call("memory_index", "r-0")["result"]
                call("memory_delete", "r-0", memory_id=made["id"], expected_version=2)
                assert call("session_search", "r-0", query="staging cluster")["result"]
                assert call("session_confirm", f"p-{n}")["header"].startswith("project: plain [")
                assert call("session_register", f"l-{n}")["header"].startswith("project: late [")
            assert client.close() == 0
        assert self.count(side, "changes") == before + 3 * self.runs
        for letter, name in (("p", "plain"), ("l", "late")):
            there = self.count(side, f"sessions AS s JOIN projects AS p ON p.id = s.project_id WHERE p.name = '{name}' "
                                     f"AND harness = 'codex' AND status = 'registered' AND session_id LIKE '{letter}-%'")
            assert there == self.runs, f"{there} of {self.runs} sessions {letter}- were registered to {name}"
        for tool, seconds in sorted(times.items()):
            self.report.case(tool, seconds, WARM_MS)

    # ------------------------------------------------------------ memory

    def _timed(self, command: list[str]) -> tuple[list[str], Path]:
        """`command` under the system's own record of its lifetime peak, and that record."""
        self.copies += 1
        record = self.seed.with_name(f"time-{self.copies}")
        return ["/usr/bin/time", "-l", "-o", str(record), *command], record

    @staticmethod
    def _peak(record: Path) -> int:
        return int(re.search(r"(\d+)\s+peak memory footprint", record.read_text())[1])

    def self_check(self) -> None:
        source, probe = self.work / "probe.c", self.work / "probe"
        source.write_text(PROBE)
        where = {"home": self.sandbox.home, "root": self.seed, "cwd": self.work}
        _checked(run(["/usr/bin/cc"], ["-o", str(probe), str(source)], **where))
        command, record = self._timed([str(probe)])
        with (self.work / "probe.stderr").open("wb") as stderr:
            process = start(command, [], stderr=stderr, **where)
        seen = []
        for said in (b"held\n", b"given back\n"):
            assert process.stdout.readline() == said
            seen.append(footprint(_only_child(process.pid)))
            process.stdin.write(b"\n")
            process.stdin.flush()
        process.communicate()
        assert process.returncode == 0
        held, settled, peak = *seen, self._peak(record)
        self.report.memory["self_check"] = {"held": held, "settled": settled, "peak": peak}
        print(f"  the probe: {held / MB:.2f} MB held, {settled / MB:.2f} MB after giving back, peak {peak / MB:.2f} MB")
        assert held >= 40 * MB and peak >= 40 * MB and 0 < settled < 2 * MB, "the measuring of memory is wrong"

    def memory(self) -> None:
        side = self.side()
        side.impl, record = self._timed(RS)
        before, good, settled = self.count(side, "memories"), 0, []
        with self.report.part("memory"):
            client = Client(side, harness="cursor", cwd=self.work / "plain")
            client.initialize()
            server = _only_child(client.process.pid)
            for n, text in enumerate(self.texts):
                good += not client.call("memory_write", {"content": text, "type": "project"})["isError"]
                if n >= len(self.texts) * 3 // 4:
                    settled.append(footprint(server))
            assert client.close() == 0
        assert good == self.count(side, "memories") - before == len(self.texts), \
            f"{good} of {len(self.texts)} writes succeeded, and the policy refuses none of them"
        peak, level = self._peak(record), sum(settled) // len(settled)
        assert max(settled) <= peak
        self.report.memory.update(writes=good, peak=peak, settled=level, samples=settled)
        print(f"  {good} of {len(self.texts)} writes succeeded (the policy refuses none of them)\n"
              f"  lifetime peak {peak} bytes = {peak / MB:.2f} MB, limit {PEAK_MB}: "
              f"{'held' if peak <= PEAK_MB * MB else 'MISSED'}\n"
              f"  settled {level} bytes = {level / MB:.2f} MB (mean after each of the last {len(settled)} writes), "
              f"{(peak - level) / MB:.2f} MB below the peak\n"
              f"  the target beside the gate (peak {D3_PEAK_MB}, settled {D3_SETTLED_MB}): "
              f"{'held' if peak <= D3_PEAK_MB * MB and level <= D3_SETTLED_MB * MB else 'MISSED'}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.partition("\n")[0])
    parser.add_argument("--runs", type=int, default=FULL)
    parser.add_argument("--out", type=Path, help="every sample, as JSON")
    options = parser.parse_args()
    assert sys.platform == "darwin", "macOS only"
    # as the compat suite does it: a home and a store in a temporary directory, for this
    # process too, and no process started outside it
    conftest.pytest_configure(None)
    harness.TMP_PATH = conftest.SESSION
    report = Report(options.runs)
    try:
        with report.part("before the run"):
            time.sleep(5)
        bench = Bench(conftest.SESSION, report)
        bench.self_check()
        bench.memory()
        bench.cold_write()
        bench.warm_calls()
        bench.all_hooks()
    finally:
        conftest.pytest_unconfigure(None)
    if options.out:
        options.out.write_text(json.dumps(vars(report), indent=1) + "\n")
    missed = [case["case"] for case in report.cases if case["limit_ms"] and case["p95_ms"] > case["limit_ms"]]
    missed += ["the lifetime peak"] * (report.memory.get("peak", 0) > PEAK_MB * MB)
    for reason in report.invalid:
        print(f"NOT VALID: {reason}")
    if report.invalid:
        return 2
    print("VALID.", f"Limits missed: {', '.join(missed)}" if missed else "Every limit is held.")
    return int(bool(missed))


if __name__ == "__main__":
    raise SystemExit(main())
