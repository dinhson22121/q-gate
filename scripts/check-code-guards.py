#!/usr/bin/env python3
"""Fails when product code brings back a kind of defect that audits kept finding.

- HTTP bodies are read in capped chunks, never with .text(), .json() or .bytes().
- git is started only by the wrappers that harden it and give it a time limit.
- A router with write routes has a body limit and a request guard.
"""
import re
import sys
from pathlib import Path

GIT_WRAPPERS = {
    "crates/conventions/src/infrastructure/repo_files.rs",
    "crates/eval/src/infrastructure/git.rs",
    "crates/review/src/infrastructure/local_git.rs",
    "crates/watch/src/infrastructure/git.rs",
    "src/cli/serve.rs",
}
STARTS_PER_WRAPPER = 1
UNCHECKED = ("crates/redteam/",)

UNCAPPED_BODY = re.compile(r"\.(?:text|json|bytes)(?:::<[^;]*?>)?\(\)\s*\.await")
STARTS_GIT = re.compile(r'Command::new\(\s*(?:GIT|"git")\s*\)')
WRITE_ROUTE = re.compile(r"\b(?:post|put|delete|patch)\(\s*[a-z_:]+\s*\)")
INLINE_TESTS = re.compile(r"^#\[cfg\(test\)\]\n(?:#\[[^\n]*\]\n)*(?:pub )?mod \w+ \{", re.M)


def product_code(source: str) -> str:
    tests = INLINE_TESTS.search(source)
    return source[: tests.start()] if tests else source


def is_test_file(path: Path) -> bool:
    return "tests" in path.parts or path.stem == "tests" or path.stem.endswith("_tests")


def problems(name: str, code: str):
    def line(match):
        return code.count("\n", 0, match.start()) + 1

    for match in UNCAPPED_BODY.finditer(code):
        yield line(match), "reads a whole HTTP body: read chunks up to a limit"
    for match in list(STARTS_GIT.finditer(code))[STARTS_PER_WRAPPER if name in GIT_WRAPPERS else 0 :]:
        yield line(match), "starts git outside the wrappers: no hardening, no time limit"
    write_route = WRITE_ROUTE.search(code) if "Router::new()" in code else None
    if write_route and "DefaultBodyLimit::max(" not in code:
        yield line(write_route), "write route without a body limit"
    if write_route and "from_fn_with_state(" not in code:
        yield line(write_route), "write route without a request guard"


def main(root: Path) -> int:
    files = [path for folder in ("src", "crates") for path in sorted((root / folder).rglob("*.rs"))]
    if not files:
        print(f"no Rust files under {root}", file=sys.stderr)
        return 1
    failed = False
    for path in files:
        name = path.relative_to(root).as_posix()
        if is_test_file(path.relative_to(root)) or name.startswith(UNCHECKED):
            continue
        for line, problem in problems(name, product_code(path.read_text(encoding="utf-8"))):
            failed = True
            print(f"{name}:{line}: {problem}", file=sys.stderr)
    if not failed:
        print("code guards hold")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent))
