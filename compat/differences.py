"""Every difference between the two implementations a compat case may allow.

A name maps to the item number of the list of differences in the design (0: the
version itself, which is not an item of that list). A case names the ones it
expects (`allow=`); anything else that differs fails. `MASKS` says what part of
an output a name covers: that part is compared by presence only.
"""

from __future__ import annotations

import re

DIFFERENCES: dict[str, int] = {
    "version-string": 0,   # Python prints 0.1.0, Rust 0.2.0
    # a store below schema 6: Python names a stale version, Rust says what can upgrade
    "needs-upgrade-line": 10,
    # a command line that is no command: each parser words its own refusal
    "usage-text": 9,
    # the MCP server: what it says of itself, and what Python's library adds to a result
    "server-info": 7,
    "fastmcp-meta": 7,
    "tool-annotations": 6,  # Python has none
    "argument-errors": 8,   # each side words its own refusal of a call's arguments
}

MASKS: dict[str, re.Pattern[str]] = {
    "version-string": re.compile(r"\A[0-9]+\.[0-9]+\.[0-9]+\n\Z"),
    # the end of the one line, after the version found, which stays compared
    "needs-upgrade-line": re.compile(
        r"(?<=; this memriver )needs schema version "
        r"(?:4|6\. Upgrade the store to version 6 with an earlier memriver release first)\n\Z"),
    # the whole of what a parser prints when it refuses: it starts with the usage line
    # (Python) or with the error (Rust), and nothing else of an output starts so
    "usage-text": re.compile(r"\A(?:usage: memriver\b|error: )[^\0]*\Z"),
    # lines of what `mcp_client` shows of an answer
    "server-info": re.compile(r'^(?:version: "[0-9]+\.[0-9]+\.[0-9]+"|capabilities: \{.*"tools": .*\})$',
                              re.MULTILINE),
    "fastmcp-meta": re.compile(
        r'^_meta: (?:null|\{"fastmcp": \{(?:"wrap_result": true|"tags": \[\])\}\})$', re.MULTILINE),
    "tool-annotations": re.compile(r"^annotations: (?:null|\{.*\})$", re.MULTILINE),
    # the whole text, up to the lines that say what else the result holds
    "argument-errors": re.compile(
        r"\A(?:[0-9]+ validation errors? for call\[[a-z_]+\]\n|invalid arguments for [a-z_]+: )"
        r"[^\0]*(?=\nstructured: none\n)"),
}
