#!/usr/bin/env python3
"""Enforce pinvou3 module and platform boundaries without third-party packages.

The checked-in baseline records existing architecture debt. A check passes when
the debt stays unchanged or decreases; new violation kinds, new files/edges, and
increased counts fail. This makes the guard useful before the migration is fully
complete without normalising new debt.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict
from pathlib import Path
from typing import Iterable


SCHEMA_VERSION = 1
DEFAULT_BASELINE = Path("scripts/architecture-baseline.json")
# Append-only ledger of detection-rule retirements. The RETIRED_DETECTION_RULES
# line alone is not durable: a later change can delete the entry (while the
# rule stays deleted) and both compare modes go green with no trace — the same
# wholesale-removal bypass the retirement exists to gate. Each ledger record
# pins the rule name and its last-recorded debt counts, and the guard fails
# closed in every direction a retirement can drift (round-5 review minor 1).
DEFAULT_RETIREMENTS = Path("scripts/architecture-retirements.json")
# The only subtrees the scanner reads; materializing them is enough to
# re-measure a target branch without checking it out (no submodules involved).
SCANNED_PATHS = (
    "pinvou3-app/src",
    "pinvou3-app/src-tauri/src",
    "pinvou3-app/src-tauri/resources/common",
    # The CLI rule (rust_cli_reaches_past_pinvou3_lib) reads this subtree on
    # the candidate tree; archiving it here lets the state_from_git ratchet
    # measure a real ceiling for it on the target branch too (r2 review
    # minor: without it the ceiling stayed 0 and any future legalization of
    # genuinely pre-existing CLI debt false-failed).
    "pinvou-cli/crates",
)
FRONTEND_SUFFIXES = {".html", ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx"}
ROOT_MODULE = "<root>"
# Detection rules deliberately retired from this scanner. Removing a rule
# (and its baseline entries) otherwise leaves no trace in either compare
# mode: the ratchet iterates only candidate rules and plain compare only
# sees the union of measured and baseline keys, so a wholesale rule removal
# silently unmonitored the debt the baseline had legalized (round-4 review
# MAJOR-1, probe-verified). A retirement must land the rule name here in
# the same reviewed change that drops it — renames included (retire the old
# name; the new name legalizes through the normal measured-ceiling path) —
# and must add a matching record to the retirement ledger; the guard
# validates both directions (a live rule listed as retired fails, and a
# ledger record whose retirement marker was dropped while the rule stays
# absent fails too).
RETIRED_DETECTION_RULES: frozenset[str] = frozenset()
def normalize(path: Path, root: Path) -> str:
    return path.resolve().relative_to(root.resolve()).as_posix()


def source_files(root: Path, directory: str, suffixes: set[str]) -> Iterable[Path]:
    base = root / directory
    if not base.exists():
        return []
    return (
        path
        for path in base.rglob("*")
        if path.is_file() and path.suffix.lower() in suffixes
    )


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def git_head(root: Path) -> str:
    try:
        return subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=root, text=True, stderr=subprocess.DEVNULL
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def baseline_from_git(root: Path, ref: str, relative_path: Path) -> dict | None:
    git_path = relative_path.as_posix()
    try:
        subprocess.check_call(
            ["git", "rev-parse", "--verify", f"{ref}^{{commit}}"],
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except (OSError, subprocess.CalledProcessError) as error:
        raise ValueError(f"Git base ref is unavailable: {ref}") from error
    try:
        content = subprocess.check_output(
            ["git", "show", f"{ref}:{git_path}"],
            cwd=root,
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except (OSError, subprocess.CalledProcessError):
        return None
    try:
        return json.loads(content)
    except json.JSONDecodeError as error:
        raise ValueError(f"invalid baseline at {ref}:{git_path}: {error}") from error


def git_tree_has_path(root: Path, ref: str, path: str) -> bool:
    try:
        subprocess.check_call(
            ["git", "cat-file", "-e", f"{ref}:{path}"],
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except (OSError, subprocess.CalledProcessError):
        return False
    return True


def state_from_git(root: Path, ref: str) -> dict | None:
    """Measure the target branch's actual debt with this guard's own rules.

    Detection capability can legitimately change between the target branch and
    this change (the token-based import resolver, for example, sees alias-fed
    feature edges the target branch's regex-based guard was blind to). A
    baseline may only legalize debt that genuinely exists on the target
    branch, so the ratchet needs the target's counts under the candidate's
    rules, not the target's own — possibly blinder — baseline. Returns None
    when the ref carries none of the scanned subtrees.
    """
    paths = [path for path in SCANNED_PATHS if git_tree_has_path(root, ref, path)]
    if not paths:
        return None
    with tempfile.TemporaryDirectory() as temp_dir:
        target_root = Path(temp_dir)
        archive = subprocess.Popen(
            ["git", "archive", ref, "--", *paths],
            cwd=root,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        extract = subprocess.Popen(
            # Native Windows tar defaults to the tape device unless the
            # archive is selected explicitly; stdin piping must pass -f -.
            ["tar", "-x", "-f", "-", "-C", str(target_root)],
            stdin=archive.stdout,
            stderr=subprocess.PIPE,
        )
        archive.stdout.close()
        extract_error = extract.communicate()[1]
        archive_error = archive.communicate()[1]
        if archive.returncode or extract.returncode:
            detail = (archive_error or extract_error or b"").decode(
                "utf-8", "replace"
            ).strip()
            raise ValueError(
                f"cannot materialize {ref} for re-measurement: {detail}"
            )
        return current_state(target_root)


def rust_module_path(path: Path, rust_root: Path) -> tuple[str, ...]:
    """Map a Rust source file to its filesystem-backed crate module path."""
    parts = path.resolve().relative_to(rust_root.resolve()).parts
    if parts[-1] in {"lib.rs", "main.rs"}:
        return tuple(parts[:-1])
    if parts[-1] == "mod.rs":
        return tuple(parts[:-1])
    return tuple(parts[:-1]) + (Path(parts[-1]).stem,)


def rust_inline_module_paths(
    tokens: tuple[str, ...], module_path: tuple[str, ...]
) -> tuple[tuple[str, ...], ...]:
    """Return the lexical Rust module containing each token."""
    scopes: list[tuple[str, ...]] = []
    stack: list[tuple[str, ...]] = []
    current = module_path
    for index, token in enumerate(tokens):
        scopes.append(current)
        if token == "{":
            stack.append(current)
            if index >= 2 and tokens[index - 2] == "mod" and re.fullmatch(
                r"[A-Za-z_][A-Za-z_0-9]*", tokens[index - 1]
            ):
                current += (tokens[index - 1],)
        elif token == "}" and stack:
            current = stack.pop()
    return tuple(scopes)


def rust_brace_depths(tokens: tuple[str, ...]) -> tuple[int, ...]:
    depths: list[int] = []
    depth = 0
    for token in tokens:
        depths.append(depth)
        depth += (token == "{") - (token == "}")
    return tuple(depths)


def rust_literal_string(text: str, span: tuple[str, int, int]) -> str | None:
    if span[0] != "<literal>":
        return None
    literal = text[span[1] : span[2]]
    if literal.startswith('"'):
        try:
            value = json.loads(literal)
            return value if isinstance(value, str) else None
        except json.JSONDecodeError:
            return None
    raw = re.fullmatch(r'r(#{0,255})"(.*)"\1', literal, re.DOTALL)
    return raw.group(2) if raw else None


def rust_delimiter_end(
    tokens: tuple[str, ...], start: int, opening: str, closing: str
) -> int | None:
    if tokens[start : start + 1] != (opening,):
        return None
    depth = 1
    cursor = start + 1
    while cursor < len(tokens):
        depth += (tokens[cursor] == opening) - (tokens[cursor] == closing)
        if depth == 0:
            return cursor
        cursor += 1
    return None


def rust_module_paths(
    files: list[Path], rust_root: Path
) -> tuple[dict[Path, tuple[str, ...]], set[Path], dict[str, tuple[str, ...]]]:
    """Resolve `#[path] mod` children from the declaring module, not their disk layout.

    A file can be reached through several conditional declarations. If those
    declarations disagree, report the ambiguity rather than guess a module.
    """
    paths = {path.resolve(): rust_module_path(path, rust_root) for path in files}
    declarations: list[tuple[Path, Path, tuple[str, ...], str | None]] = []
    ambiguous: set[Path] = set()
    for path in files:
        text = read_text(path)
        if not ("path" in text or "include" in text):
            continue
        spans = rust_syntax_token_spans(text)
        tokens = tuple(token for token, _, _ in spans)
        scopes = rust_inline_module_paths(tokens, ())
        for index in range(len(tokens)):
            if tokens[index : index + 2] == ("include", "!"):
                end = rust_delimiter_end(tokens, index + 2, "(", ")")
                child: Path | None = None
                body = tokens[index + 3 : end] if end is not None else ()
                if len(body) == 1 and body[0] == "<literal>":
                    literal = rust_literal_string(text, spans[index + 3])
                    if literal is not None:
                        child = (path.parent / literal).resolve()
                elif body[:6] == ("concat", "!", "(", "env", "!", "("):
                    env_end = rust_delimiter_end(tokens, index + 8, "(", ")")
                    concat_end = rust_delimiter_end(tokens, index + 5, "(", ")")
                    if (
                        env_end == index + 10
                        and concat_end is not None
                        and tokens[index + 9] == "<literal>"
                        and tokens[env_end + 1 : env_end + 3] == (",", "<literal>")
                        and tokens[env_end + 3 : concat_end] in {(), (",",)}
                        and rust_literal_string(text, spans[index + 9]) == "CARGO_MANIFEST_DIR"
                    ):
                        suffix = rust_literal_string(text, spans[env_end + 2])
                        if suffix is not None and suffix.startswith("/src/"):
                            child = (rust_root / suffix[len("/src/") :]).resolve()
                if child not in paths:
                    ambiguous.add(path.resolve())
                else:
                    declarations.append((path.resolve(), child, scopes[index], None))
                continue

            if tokens[index : index + 2] != ("#", "["):
                continue
            attr_end = rust_delimiter_end(tokens, index + 1, "[", "]")
            if attr_end is None:
                ambiguous.add(path.resolve())
                continue
            if tokens[index + 2 : index + 3] not in {("path",), ("cfg_attr",)}:
                continue
            path_values: list[str] = []
            for at in range(index + 2, attr_end):
                if tokens[at : at + 2] != ("path", "="):
                    continue
                value = rust_literal_string(text, spans[at + 2]) if at + 2 < len(spans) else None
                if value is None:
                    ambiguous.add(path.resolve())
                else:
                    path_values.append(value)
            if not path_values:
                continue
            cursor = attr_end + 1
            while tokens[cursor : cursor + 2] == ("#", "["):
                other_end = rust_delimiter_end(tokens, cursor + 1, "[", "]")
                if other_end is None:
                    ambiguous.add(path.resolve())
                    break
                cursor = other_end + 1
            if tokens[cursor : cursor + 1] == ("pub",):
                cursor += 1
                if tokens[cursor : cursor + 1] == ("(",):
                    visibility_end = rust_delimiter_end(tokens, cursor, "(", ")")
                    cursor = visibility_end + 1 if visibility_end is not None else len(tokens)
            if (
                tokens[cursor : cursor + 1] != ("mod",)
                or cursor + 1 >= len(tokens)
                or not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", tokens[cursor + 1])
                or tokens[cursor + 2 : cursor + 3] != (";",)
            ):
                ambiguous.add(path.resolve())
                continue
            if scopes[index]:
                ambiguous.add(path.resolve())
                continue
            for child_name in path_values:
                child = (path.parent / child_name).resolve()
                if child not in paths:
                    ambiguous.add(path.resolve())
                else:
                    declarations.append((path.resolve(), child, scopes[index], tokens[cursor + 1]))

    for _ in range(len(paths) + 1):
        explicit: dict[Path, set[tuple[str, ...]]] = defaultdict(set)
        for parent, child, inline_scope, name in declarations:
            if parent not in ambiguous:
                explicit[child].add(paths[parent] + inline_scope + ((name,) if name else ()))
        changed = False
        for child, candidates in explicit.items():
            if len(candidates) != 1:
                ambiguous.add(child)
                continue
            resolved = next(iter(candidates))
            if paths[child] != resolved:
                paths[child] = resolved
                changed = True
        if not changed:
            break
    else:
        ambiguous.update(child for _, child, _, _ in declarations)
    aliases: dict[str, tuple[str, ...]] = {}
    crate_root = (rust_root / "lib.rs").resolve()
    for parent, child, inline_scope, name in declarations:
        if parent != crate_root or parent in ambiguous or inline_scope or name is None:
            continue
        relative = child.relative_to(rust_root.resolve()).parts
        if not relative or relative[0] not in {"app", "features", "platform", "core"}:
            continue
        if len(relative) == 2 and relative[1] == "mod.rs":
            prefix = (relative[0],)
        elif len(relative) >= 3:
            prefix = (relative[0], relative[1])
        else:
            prefix = (relative[0], Path(relative[1]).stem)
        prior = aliases.get(name)
        if prior is not None and prior != prefix:
            ambiguous.add(parent)
        aliases[name] = prefix
    return paths, ambiguous, aliases


def rust_use_token_spans(tokens: tuple[str, ...]) -> list[tuple[int, int]]:
    spans: list[tuple[int, int]] = []
    index = 0
    while index < len(tokens):
        if tokens[index] != "use":
            index += 1
            continue
        end = index + 1
        depth = 0
        while end < len(tokens):
            depth += (tokens[end] == "{") - (tokens[end] == "}")
            if tokens[end] == ";" and depth == 0:
                break
            end += 1
        spans.append((index, end))
        index = end + 1
    return spans


def relative_rust_path(
    parts: tuple[str, ...], module_path: tuple[str, ...]
) -> tuple[str, ...] | None:
    """Resolve `self::`/`super::` from the source file's real module."""
    if not parts or parts[0] not in {"self", "super"}:
        return None
    cursor = 1
    base = module_path
    if parts[0] == "super":
        if not base:
            return None
        base = base[:-1]
        while cursor < len(parts) and parts[cursor] == "super":
            if not base:
                return None
            base = base[:-1]
            cursor += 1
    return base + parts[cursor:]


def canonical_crate_module_path(
    path: tuple[str, ...], aliases: dict[str, tuple[str, ...]]
) -> tuple[str, ...]:
    return aliases[path[0]] + path[1:] if path and path[0] in aliases else path


def crate_references(
    text: str,
    aliases: dict[str, tuple[str, ...]],
    module_path: tuple[str, ...] = (),
    extern_aliases: dict[str, tuple[str, ...]] | None = None,
) -> list[tuple[str, str]]:
    """Find crate-layer references after lexical normalization of Rust paths."""
    refs: list[tuple[str, str]] = []
    tokens = rust_syntax_tokens(text)
    scopes = rust_inline_module_paths(tokens, module_path)
    import_spans = rust_use_token_spans(tokens)
    root_layers = {"app", "features", "platform", "core"}
    for index, token in enumerate(tokens):
        if token in {"self", "super"} and tokens[index + 1 : index + 3] == (":", ":"):
            if any(start <= index <= end for start, end in import_spans):
                continue
            if tokens[index - 2 : index] == (":", ":"):
                continue
            parts = [token]
            cursor = index + 3
            while cursor < len(tokens) and re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", tokens[cursor]):
                parts.append(tokens[cursor])
                cursor += 1
                if tokens[cursor : cursor + 2] != (":", ":"):
                    break
                cursor += 2
            canonical = relative_rust_path(tuple(parts), scopes[index])
            if canonical:
                canonical = canonical_crate_module_path(canonical, aliases)
            if canonical and len(canonical) >= 2 and canonical[0] in root_layers:
                refs.append((canonical[0], canonical[1]))
        if token != "crate" or tokens[index + 1 : index + 3] != (":", ":"):
            continue
        first = tokens[index + 3 : index + 4]
        if not first:
            continue
        target = aliases.get(first[0])
        if first[0] in aliases:
            if not any(start <= index <= end for start, end in import_spans):
                path = list(target)
                cursor = index + 4
                while tokens[cursor : cursor + 2] == (":", ":") and re.fullmatch(
                    r"[A-Za-z_][A-Za-z_0-9]*", tokens[cursor + 2] if cursor + 2 < len(tokens) else ""
                ):
                    path.append(tokens[cursor + 2])
                    cursor += 3
                if len(path) >= 2:
                    refs.append((path[0], path[1]))
                elif len(path) == 1:
                    refs.append((path[0], ROOT_MODULE))
        elif (
            first[0] in root_layers
            and tokens[index + 4 : index + 6] == (":", ":")
            and tokens[index + 6 : index + 7]
            and re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", tokens[index + 6])
        ):
            refs.append((first[0], tokens[index + 6]))

    refs.extend(_crate_root_alias_references(tokens, aliases, module_path, extern_aliases=extern_aliases))
    return refs


def crate_root_alias_references(
    text: str,
    aliases: dict[str, tuple[str, ...]] | None = None,
    module_path: tuple[str, ...] = (),
    exported_aliases: dict[str, tuple[str, ...]] | None = None,
    extern_aliases: dict[str, tuple[str, ...]] | None = None,
) -> list[tuple[str, str]]:
    """Resolve root aliases from source; internal callers can reuse their tokens."""
    return _crate_root_alias_references(
        rust_syntax_tokens(text), aliases, module_path, exported_aliases, extern_aliases
    )


def _crate_root_alias_references(
    tokens: tuple[str, ...],
    aliases: dict[str, tuple[str, ...]] | None = None,
    module_path: tuple[str, ...] = (),
    exported_aliases: dict[str, tuple[str, ...]] | None = None,
    extern_aliases: dict[str, tuple[str, ...]] | None = None,
) -> list[tuple[str, str]]:
    """Resolve root aliases by lexical block and Rust module ownership.

    Item imports are visible throughout their own block, regardless of order.
    Blocks inherit names, but child modules do not inherit a parent's bare use.
    Explicit self/super paths resolve from the corresponding module scope.
    Conflicting bindings and cycles are reported rather than guessed.
    """
    aliases = aliases or {}
    extern_aliases = extern_aliases or {}
    modules = rust_inline_module_paths(tokens, module_path)
    import_spans = rust_use_token_spans(tokens)
    root_layers = {"app", "features", "platform", "core"}
    refs: list[tuple[str, str]] = []
    token_scope: list[int] = []
    parents: dict[int, int | None] = {0: None}
    module_scopes = {0}
    scope_modules = {0: module_path}
    stack = [0]
    for index, token in enumerate(tokens):
        token_scope.append(stack[-1])
        if token == "{":
            child = len(parents)
            parents[child] = stack[-1]
            is_module = index >= 2 and tokens[index - 2] == "mod"
            if is_module:
                module_scopes.add(child)
                scope_modules[child] = modules[index] + (tokens[index - 1],)
            stack.append(child)
        elif token == "}" and len(stack) > 1:
            stack.pop()

    def module_scope(scope: int) -> int:
        while scope not in module_scopes:
            scope = parents[scope]
        return scope

    def names(parts: tuple[str, ...]) -> tuple[str, ...]:
        return tuple(part for part in parts if re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", part))

    def use_items(parts: tuple[str, ...], prefix: tuple[str, ...] = ()) -> list[tuple[tuple[str, ...], str]]:
        if "{" in parts:
            opening = parts.index("{")
            head = names(parts[:opening])
            depth = 1
            closing = opening + 1
            while closing < len(parts) and depth:
                depth += (parts[closing] == "{") - (parts[closing] == "}")
                closing += 1
            if depth:
                return []
            nested = parts[opening + 1 : closing - 1]
            result: list[tuple[tuple[str, ...], str]] = []
            start = 0
            depth = 0
            for index, part in enumerate(nested + (",",)):
                depth += (part == "{") - (part == "}")
                if part == "," and depth == 0:
                    result.extend(use_items(nested[start:index], prefix + head))
                    start = index + 1
            return result
        if not parts:
            return []
        if "*" in parts:
            path = prefix + names(parts[: parts.index("*")])
            return [(path, "*")] if path else []
        alias_at = parts.index("as") if "as" in parts else len(parts)
        path = prefix + names(parts[:alias_at])
        if not path:
            return []
        if path[-1] == "self":
            path = path[:-1]
        if not path:
            return []
        local = parts[alias_at + 1] if alias_at < len(parts) and alias_at + 1 < len(parts) else path[-1]
        return [(path, local)]


    # Each declaration is retained: a second use must not overwrite the first.
    declarations: dict[tuple[int, str], list[tuple[str, ...]]] = defaultdict(list)
    imports: list[tuple[int, int, tuple[str, ...], str]] = []
    for start, finish in import_spans:
        scope = token_scope[start]
        if exported_aliases is not None and scope != 0:
            continue
        for path, local in use_items(tokens[start + 1:finish]):
            imports.append((start, finish, path, local))
            if local not in {"*", "_"}:
                declarations[(scope, local)].append(path)
    for index in range(len(tokens) - 4):
        if tokens[index:index + 4] == ("extern", "crate", "self", "as"):
            scope = token_scope[index]
            if exported_aliases is None or scope == 0:
                declarations[(scope, tokens[index + 4])].append(("crate",))

    ambiguous: set[tuple[int, str]] = set()
    cache: dict[tuple[int, str], tuple[str, ...] | None] = {}

    def lookup(name: str, scope: int) -> tuple[int, str] | None:
        while True:
            key = (scope, name)
            if key in declarations:
                return key
            if scope in module_scopes or parents[scope] is None:
                return None
            scope = parents[scope]

    def binding(key: tuple[int, str], visiting: set[tuple[int, str]]) -> tuple[str, ...] | None:
        if key in cache:
            return cache[key]
        if key in visiting:
            ambiguous.update(visiting | {key})
            return None
        values = {canonical_path(path, key[0], visiting | {key}, declaring=key) for path in declarations[key]}
        if len(values) != 1:
            destinations = {value[:2] for value in values if value is not None and len(value) >= 2}
            if len(destinations) == 1 and all(value is not None and len(value) >= 2 for value in values):
                # cfg-selected members of one dependency destination are
                # equivalent to this layer/feature guard, not to the compiler.
                result = next(iter(destinations))
            else:
                ambiguous.add(key)
                result = None
        else:
            result = next(iter(values))
        cache[key] = result
        return result

    def qualified_alias_key(path: tuple[str, ...], scope: int) -> tuple[int, str] | None:
        owner = module_scope(scope)
        offset = 1
        if path[0] == "super":
            offset = 0
            while offset < len(path) and path[offset] == "super":
                parent = parents[owner]
                if parent is None:
                    return None
                owner = module_scope(parent)
                offset += 1
        return lookup(path[offset], owner) if offset < len(path) else None

    def canonical_path(path: tuple[str, ...], scope: int,
                       visiting: set[tuple[int, str]],
                       declaring: tuple[int, str] | None = None) -> tuple[str, ...] | None:
        if not path:
            return None
        if path[0] == "crate":
            rest = path[1:]
            return aliases[rest[0]] + rest[1:] if rest and rest[0] in aliases else rest
        if path[0] in {"self", "super"}:
            owner = module_scope(scope)
            offset = 1
            if path[0] == "super":
                offset = 0
                while offset < len(path) and path[offset] == "super":
                    parent = parents[owner]
                    if parent is None:
                        # After k consumed supers the walk has advanced the
                        # owner k module levels; the fallback must resolve
                        # only the REMAINING path (path[offset:], still
                        # starting with the super being consumed) against
                        # that advanced base. Passing the full path re-popped
                        # one level per consumed super, which both dropped
                        # true feature edges (resolved to None) and emitted
                        # phantom edges one component short of the real
                        # target (round-3 review MAJOR-2: e.g.
                        # `use super::super::import_jobs::…` inside a nested
                        # inline mod resolved to features::import_jobs
                        # instead of features::knowledge::import_jobs, and a
                        # cross-feature f1->f2 edge from mod tests vanished).
                        resolved = relative_rust_path(path[offset:], scope_modules[owner])
                        return canonical_crate_module_path(resolved, aliases) if resolved else None
                    owner = module_scope(parent)
                    offset += 1
            rest = path[offset:]
            if rest:
                key = lookup(rest[0], owner)
                if key:
                    prefix = binding(key, visiting)
                    return prefix + rest[1:] if prefix is not None else None
            resolved = scope_modules[owner] + rest
            return canonical_crate_module_path(resolved, aliases)
        key = lookup(path[0], scope)
        if key:
            # A bare import from the extern prelude (e.g. use anyhow::anyhow)
            # does not resolve its own newly declared local binding.
            if key == declaring:
                prefix = extern_aliases.get(path[0])
                return prefix + path[1:] if prefix is not None else None
            prefix = binding(key, visiting)
            return prefix + path[1:] if prefix is not None else None
        if path[0] in extern_aliases:
            return extern_aliases[path[0]] + path[1:]
        if not scope_modules[module_scope(scope)]:
            if path[0] in root_layers:
                return path
            if path[0] in aliases:
                return aliases[path[0]] + path[1:]
        return None

    for key in declarations:
        binding(key, set())
    for start, finish, path, local in imports:
        scope = token_scope[start]
        canonical = canonical_path(path, scope, set())
        if canonical is None:
            continue
        if exported_aliases is not None and scope == 0 and local not in {"*", "_"}:
            if canonical and canonical[0] in root_layers:
                exported_aliases[local] = canonical
            elif not canonical:
                exported_aliases[local] = ()
        direct = ("crate", ":", ":", canonical[0], ":", ":", canonical[1]) if len(canonical) >= 2 else ()
        declaration = tokens[start + 1:finish]
        counted = bool(direct) and any(
            declaration[offset:offset + len(direct)] == direct for offset in range(len(declaration))
        )
        # A concrete module/item import already contributes its dependency
        # at the origin. Only crate/layer aliases add downstream callsites;
        # re-importing members of a concrete alias must not count them twice.
        prefix = None
        if path[0] in {"self", "super"}:
            key = qualified_alias_key(path, scope)
            if key:
                prefix = binding(key, set())
        else:
            key = lookup(path[0], scope)
            if key:
                prefix = binding(key, set())
        if prefix and len(prefix) >= 2 and prefix[0] in root_layers:
            counted = True
        if len(canonical) >= 2 and canonical[0] in root_layers and not counted:
            refs.append((canonical[0], canonical[1]))
        elif local != "*" and len(canonical) == 1 and canonical[0] in root_layers:
            refs.append((canonical[0], ROOT_MODULE))
        if local == "*" and len(canonical) <= 1:
            refs.append((canonical[0] if canonical else "crate", "*"))
    if exported_aliases is not None:
        for (scope, name), value in cache.items():
            if scope == 0 and value == ():
                exported_aliases[name] = ()

    # rust_use_token_spans returns disjoint spans in token order. Advance once
    # through them instead of checking every import for every token.
    import_cursor = 0
    for index, token in enumerate(tokens):
        while import_cursor < len(import_spans) and import_spans[import_cursor][1] < index:
            import_cursor += 1
        if import_cursor < len(import_spans) and import_spans[import_cursor][0] <= index:
            continue
        if tokens[index + 1:index + 3] != (":", ":") or tokens[max(0, index - 2):index] == (":", ":"):
            continue
        scope = token_scope[index]
        if token in {"self", "super"}:
            # Direct module paths were already counted; handle local root aliases only.
            cursor = index
            while tokens[cursor:cursor + 1] in {("self",), ("super",)}:
                cursor += 3
            if cursor >= len(tokens):
                continue
            if not any(name == tokens[cursor] for _, name in declarations):
                continue
        else:
            key = lookup(token, scope)
            if key is None and token not in extern_aliases:
                continue
            prefix = binding(key, set()) if key else extern_aliases[token]
            if prefix is None or (prefix and (len(prefix) != 1 or prefix[0] not in root_layers)):
                continue
        parts = [token]
        cursor = index + 3
        while cursor < len(tokens) and re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", tokens[cursor]):
            parts.append(tokens[cursor])
            cursor += 1
            if tokens[cursor:cursor + 2] != (":", ":"):
                break
            cursor += 2
        canonical = canonical_path(tuple(parts), scope, set())
        if token in {"self", "super"}:
            key = qualified_alias_key(tuple(parts), scope)
            prefix = binding(key, set()) if key else None
            if prefix is None or (prefix and (len(prefix) != 1 or prefix[0] not in root_layers)):
                continue
        if canonical and len(canonical) >= 2 and canonical[0] in root_layers:
            refs.append((canonical[0], canonical[1]))
    refs.extend(("crate", "<alias-ambiguous>") for _ in ambiguous)
    return refs


def rust_root_macro_alias_risk(text: str) -> int:
    """Count root macro invocations whose expansion could introduce aliases.

    An uninvoked macro_rules definition is inert; its body must not be parsed
    as real root items. Without expansion, any top-level invocation is unknown.
    Macros invoked INSIDE an attribute (`#![doc = concat!(...)]`,
    `#[cfg_attr(...)]`, ...) are attribute payloads, not root items: crate
    documentation routinely builds its text with such calls, and counting
    them rejected documentation-only contributions as architecture debt.
    """
    tokens = rust_syntax_tokens(text)
    depths = rust_brace_depths(tokens)
    excluded = attribute_payload_token_indexes(tokens)
    return sum(
        depths[index] == 0
        and token != "macro_rules"
        and re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", token) is not None
        and tokens[index + 1 : index + 2] == ("!",)
        and tokens[index + 2 : index + 3] in {("(",), ("[",), ("{",)}
        for index, token in enumerate(tokens)
        if index not in excluded
    )


def attribute_payload_token_indexes(tokens: tuple[str, ...]) -> set[int]:
    """Indexes of the tokens that live inside a `#[...]` / `#![...]` group.

    An attribute opens as `#` (optionally `#` `!`) directly followed by `[`,
    and closes at the matching `]`. String contents never produce tokens, so
    the bracket matching sees only real expression brackets.
    """
    excluded: set[int] = set()
    index = 0
    total = len(tokens)
    while index < total:
        if (
            tokens[index] == "["
            and index >= 1
            and (
                tokens[index - 1] == "#"
                or (index >= 2 and tokens[index - 1] == "!" and tokens[index - 2] == "#")
            )
        ):
            depth = 0
            cursor = index
            while cursor < total:
                if tokens[cursor] == "[":
                    depth += 1
                elif tokens[cursor] == "]":
                    depth -= 1
                    if depth == 0:
                        break
                cursor += 1
            for inner in range(index, min(cursor + 1, total)):
                excluded.add(inner)
            index = cursor + 1
            continue
        index += 1
    return excluded


def frontend_import_target(specifier: str, source: Path, src_root: Path) -> Path | None:
    if specifier.startswith("."):
        return (source.parent / specifier).resolve()
    if specifier.startswith("@/"):
        return (src_root / specifier[2:]).resolve()
    if specifier.startswith("src/"):
        return (src_root.parent / specifier).resolve()
    return None


def scan_frontend(root: Path) -> dict[str, Counter[str]]:
    rules: dict[str, Counter[str]] = {
        "frontend_feature_imports_app": Counter(),
        "frontend_tauri_global_outside_platform": Counter(),
        "frontend_user_agent_platform_detection": Counter(),
    }
    src_root = (root / "pinvou3-app/src").resolve()
    feature_root = (src_root / "features").resolve()
    app_root = (src_root / "app").resolve()
    platform_root = (src_root / "platform").resolve()
    import_patterns = [
        re.compile(
            r"(?:^|\n)\s*(?:import|export)\s+"
            r"(?:[A-Za-z0-9_$*,{}\s]+?\s+from\s+)?[\"']([^\"']+)[\"']"
        ),
        re.compile(r"\bimport\s*\(\s*[\"']([^\"']+)[\"']\s*\)"),
    ]
    tauri_pattern = re.compile(r"\b(?:window|globalThis)\s*\.\s*__TAURI__\b")
    user_agent_pattern = re.compile(
        r"\b(?:window\s*\.\s*)?navigator\s*\.\s*(?:userAgent|userAgentData|platform)\b"
    )

    for path in source_files(root, "pinvou3-app/src", FRONTEND_SUFFIXES):
        text = read_text(path)
        relative = normalize(path, root)
        resolved = path.resolve()
        if resolved.is_relative_to(feature_root):
            for pattern in import_patterns:
                for match in pattern.finditer(text):
                    target = frontend_import_target(match.group(1), resolved, src_root)
                    if target and target.is_relative_to(app_root):
                        feature = resolved.relative_to(feature_root).parts[0]
                        _rule(rules, "frontend_feature_imports_app")[f"{feature}->{match.group(1)}"] += 1
        if not resolved.is_relative_to(platform_root):
            count = len(tauri_pattern.findall(text))
            if count:
                _rule(rules, "frontend_tauri_global_outside_platform")[relative] += count
        count = len(user_agent_pattern.findall(text))
        if count:
            _rule(rules, "frontend_user_agent_platform_detection")[relative] += count
    return rules


def rust_syntax_token_spans(text: str) -> tuple[tuple[str, int, int], ...]:
    """Tokenize Rust declarations while ignoring comments and literal contents.

    This deliberately small lexer supports nested block comments, raw strings,
    raw identifiers, characters and byte characters. Lifetimes remain tokens.
    """
    tokens: list[tuple[str, int, int]] = []
    raw_literal = re.compile(r'(?:b|c)?r(#{0,255})"')
    raw_identifier = re.compile(r"r#([A-Za-z_][A-Za-z_0-9]*)")
    identifier = re.compile(r"[A-Za-z_][A-Za-z_0-9]*")

    def character_end(start: int) -> int | None:
        """Return the end of one valid char/byte-char token, not a lifetime."""
        body = start + (2 if text.startswith("b'", start) else 1)
        if body >= len(text) or text[body] in {"'", "\r", "\n"}:
            return None
        if text[body] == "\\":
            body += 1
            if body >= len(text):
                return None
            if text[body] == "x":
                if not re.fullmatch(r"[0-9a-fA-F]{2}", text[body + 1 : body + 3]):
                    return None
                body += 3
            elif text.startswith("u{", body):
                closing = text.find("}", body + 2)
                digits = text[body + 2 : closing] if closing >= 0 else ""
                if (
                    not re.fullmatch(r"[0-9a-fA-F_]+", digits)
                    or not 1 <= sum(char != "_" for char in digits) <= 6
                ):
                    return None
                body = closing + 1
            elif text[body] in {"0", "n", "r", "t", "\\", "'", '"'}:
                body += 1
            else:
                return None
        else:
            body += 1
        return body + 1 if body < len(text) and text[body] == "'" else None

    index = 0
    while index < len(text):
        if text[index].isspace():
            index += 1
            continue
        if text.startswith("//", index):
            end = text.find("\n", index + 2)
            index = len(text) if end < 0 else end + 1
            continue
        if text.startswith("/*", index):
            depth = 1
            index += 2
            while index < len(text) and depth:
                if text.startswith("/*", index):
                    depth += 1
                    index += 2
                elif text.startswith("*/", index):
                    depth -= 1
                    index += 2
                else:
                    index += 1
            continue
        raw = raw_literal.match(text, index)
        if raw:
            start = index
            terminator = '"' + raw.group(1)
            end = text.find(terminator, raw.end())
            index = len(text) if end < 0 else end + len(terminator)
            tokens.append(("<literal>", start, index))
            continue
        raw_word = raw_identifier.match(text, index)
        if raw_word:
            tokens.append((raw_word.group(1), index, raw_word.end()))
            index = raw_word.end()
            continue
        if text[index] == '"':
            start = index
            index += 1
            while index < len(text):
                if text[index] == "\\":
                    index += 2
                elif text[index] == '"':
                    index += 1
                    break
                else:
                    index += 1
            tokens.append(("<literal>", start, index))
            continue
        if text[index] == "'" or text.startswith("b'", index):
            end = character_end(index)
            if end is not None:
                tokens.append(("<literal>", index, end))
                index = end
                continue
        word = identifier.match(text, index)
        if word:
            tokens.append((word.group(), index, word.end()))
            index = word.end()
            continue
        tokens.append((text[index], index, index + 1))
        index += 1
    return tuple(tokens)


def rust_syntax_tokens(text: str) -> tuple[str, ...]:
    return tuple(token for token, _, _ in rust_syntax_token_spans(text))


def strongly_connected_components(graph: dict[str, set[str]]) -> list[list[str]]:
    index = 0
    indices: dict[str, int] = {}
    lowlinks: dict[str, int] = {}
    stack: list[str] = []
    on_stack: set[str] = set()
    components: list[list[str]] = []

    def visit(node: str) -> None:
        nonlocal index
        indices[node] = index
        lowlinks[node] = index
        index += 1
        stack.append(node)
        on_stack.add(node)
        for target in sorted(graph.get(node, set())):
            if target not in indices:
                visit(target)
                lowlinks[node] = min(lowlinks[node], lowlinks[target])
            elif target in on_stack:
                lowlinks[node] = min(lowlinks[node], indices[target])
        if lowlinks[node] == indices[node]:
            component: list[str] = []
            while stack:
                target = stack.pop()
                on_stack.remove(target)
                component.append(target)
                if target == node:
                    break
            if len(component) > 1 or node in graph.get(node, set()):
                components.append(sorted(component))

    nodes = set(graph)
    for targets in graph.values():
        nodes.update(targets)
    for node in sorted(nodes):
        if node not in indices:
            visit(node)
    return sorted(components)


def target_cfg_allowed(relative: str) -> bool:
    # lib.rs is the composition root; platform selection is legitimate there.
    return "/platform/" in f"/{relative}" or relative.endswith("/src/lib.rs")


def platform_detail_allowed(relative: str) -> bool:
    return "/platform/" in f"/{relative}"


def file_exception_allowed(text: str, exception: str) -> bool:
    """Return whether a reasoned file-level exception appears near the header."""
    header = "\n".join(text.splitlines()[:20])
    pattern = re.compile(
        rf"(?m)^[ \t]*//[ \t]*architecture-guard:[ \t]*"
        rf"allow-{re.escape(exception)}[ \t]+--[ \t]+\S[^\r\n]*$"
    )
    return bool(pattern.search(header))


def count_platform_cfgs(text: str) -> int:
    """Count platform selectors inside cfg/cfg_attr expressions.

    Rust accepts both key/value selectors (`target_os = "windows"`,
    `target_arch = "aarch64"`, ...) and shorthand predicates (`windows`,
    `unix`).  Keep the scanner deliberately syntax-light, but balance nested
    parentheses so `all(...)`, `any(...)` and `not(...)` are covered without
    matching ordinary prose or identifiers outside cfg expressions.
    """
    invocation = re.compile(r"\b(?:cfg|cfg_attr)\s*!?\s*\(")
    target_selector = re.compile(
        r"\b(?:target_os|target_arch|target_family|target_env|target_vendor|"
        r"target_endian|target_pointer_width|target_abi)\s*="
    )
    shorthand_selector = re.compile(r"(?<![A-Za-z0-9_])(?:windows|unix)(?![A-Za-z0-9_])")
    count = 0
    for match in invocation.finditer(text):
        cursor = match.end()
        depth = 1
        while cursor < len(text) and depth:
            if text[cursor] == "(":
                depth += 1
            elif text[cursor] == ")":
                depth -= 1
            cursor += 1
        if depth:
            continue
        expression = text[match.end() : cursor - 1]
        count += len(target_selector.findall(expression))
        expression_without_strings = re.sub(r'"(?:\\.|[^"\\])*"', '""', expression)
        count += len(shorthand_selector.findall(expression_without_strings))
    return count


RUST_RULE_KEYS = (
    "rust_feature_depends_on_app",
    "rust_crate_root_glob_imports",
    "rust_crate_root_alias_ambiguous",
    "rust_module_path_ambiguous",
    "rust_platform_depends_on_upper_layer",
    "rust_cyclic_feature_dependencies",
    "rust_target_cfg_outside_adapter",
    "rust_platform_details_outside_adapter",
    "rust_tauri_commands_outside_app",
    "rust_tauri_handler_outside_app",
    "rust_external_group_kill_spawn",
    "rust_cli_reaches_past_pinvou3_lib",
)


def _rule(rules, name):
    """写出端统一取计数器：登记表删除了规则而写出场点仍在时，以此
    命名失败代替裸 KeyError——compare() 的同文案（「未经退役删除检测
    规则」）由此在扫描期即出现，而不是等移除完整到能进 compare
    （round-9 评审）。"""
    counter = rules.get(name)
    if counter is None:
        raise ValueError(
            f"detection rule removed from the scanner without retirement: {name}")
    return counter


def scan_rust(root: Path) -> tuple[dict[str, Counter[str]], list[list[str]]]:
    rules: dict[str, Counter[str]] = {name: Counter() for name in RUST_RULE_KEYS}
    rust_root = root / "pinvou3-app/src-tauri/src"
    rust_files = list(source_files(root, "pinvou3-app/src-tauri/src", {".rs"}))
    module_paths, ambiguous_module_paths, aliases = rust_module_paths(rust_files, rust_root)
    lib_rs = (rust_root / "lib.rs").resolve()
    extern_aliases: dict[str, tuple[str, ...]] = {}
    if lib_rs in module_paths:
        exported: dict[str, tuple[str, ...]] = {}
        lib_text = read_text(lib_rs)
        lib_tokens = rust_syntax_tokens(lib_text)
        lib_depths = rust_brace_depths(lib_tokens)
        for index in range(len(lib_tokens) - 4):
            if lib_depths[index] == 0 and lib_tokens[index:index + 4] == ("extern", "crate", "self", "as"):
                extern_aliases[lib_tokens[index + 4]] = ()
        crate_root_alias_references(lib_text, aliases, (), exported)
        macro_risk = rust_root_macro_alias_risk(lib_text)
        if macro_risk:
            _rule(rules, "rust_crate_root_alias_ambiguous")[normalize(lib_rs, root)] += macro_risk
        for local, canonical in exported.items():
            if local in aliases and aliases[local] != canonical:
                ambiguous_module_paths.add(lib_rs)
            aliases[local] = canonical
    graph: dict[str, set[str]] = defaultdict(set)
    feature_edge_counts: Counter[tuple[str, str]] = Counter()
    tauri_command_pattern = re.compile(r"#\s*\[\s*tauri\s*::\s*command\b")
    tauri_handler_pattern = re.compile(r"generate_handler\s*!\s*\[(.*?)\]", re.DOTALL)
    # Process-group kills must be issued through kill(2) directly. Never
    # spawn an external `kill` binary: procps-ng 4.0.4 misparses the valid
    # negative pid in `kill -9 -<pgid>` as -1 (kill(-1) signals every process
    # of the user and took down whole desktop sessions; see
    # platform::process::kill_process_tree). The rule applies to every Rust
    # file: platform/os/posix.rs carries the live Unix kill_pid_tree
    # (consumed by linux and, via the unsupported.rs re-export, by macOS), so
    # no file-level exception may waive it.
    external_group_kill_patterns = [
        re.compile(r'Command\s*::\s*new\s*\(\s*"(?:[^"]*/)?kill"'),
        re.compile(r'::\s*new\s*\(\s*"(?:[^"]*/)?kill"\s*\)'),
        re.compile(r'Path\s*::\s*new\s*\(\s*"(?:[^"]*/)?kill"'),
        re.compile(r'connector_cli_command\s*\(\s*[^,()]*,\s*"kill"'),
    ]
    platform_detail_patterns = [
        re.compile(r"\bpowershell(?:\.exe)?\b", re.IGNORECASE),
        re.compile(r"\bxdg-open\b"),
        re.compile(r"\bDBUS_SESSION_BUS_ADDRESS\b"),
        re.compile(r"\bORT_DYLIB_PATH\b"),
        re.compile(r"\bWEBKIT_(?:DISABLE|DMABUF|FORCE|WEB_RENDER)[A-Z0-9_]*\b"),
        re.compile(r"\b(?:HKEY_[A-Z_]+|Win32::System::Registry)\b"),
        re.compile(
            r'Command\s*::\s*new\s*\(\s*"(?:open|explorer(?:\.exe)?|reg(?:\.exe)?)"'
        ),
    ]

    for path in rust_files:
        text = read_text(path)
        relative = normalize(path, root)
        resolved = path.resolve()
        module_path = module_paths[resolved]
        layer_path = canonical_crate_module_path(module_path, aliases)
        if resolved in ambiguous_module_paths:
            _rule(rules, "rust_module_path_ambiguous")[relative] += 1
        references = crate_references(text, aliases, module_path, extern_aliases)
        for layer, target in references:
            if target == "<alias-ambiguous>":
                _rule(rules, "rust_crate_root_alias_ambiguous")[relative] += 1
            elif target == "*":
                _rule(rules, "rust_crate_root_glob_imports")[relative] += 1
            elif layer == "features" and target == ROOT_MODULE:
                _rule(rules, "rust_crate_root_glob_imports")[relative] += 1
        if len(layer_path) >= 2 and layer_path[0] == "features":
            source_feature = layer_path[1]
            for layer, target in references:
                if target == "*" or (layer == "features" and target == ROOT_MODULE):
                    continue
                if layer == "app":
                    _rule(rules, "rust_feature_depends_on_app")[f"{source_feature}->{target}"] += 1
                elif layer == "features" and target != source_feature:
                    graph[source_feature].add(target)
                    feature_edge_counts[(source_feature, target)] += 1
        if layer_path[:1] == ("platform",):
            for layer, target in references:
                if target == "*":
                    continue
                if layer in {"app", "features"}:
                    _rule(rules, "rust_platform_depends_on_upper_layer")[
                        f"{relative}->{layer}::{target}"
                    ] += 1
        target_count = count_platform_cfgs(text)
        if (
            target_count
            and not target_cfg_allowed(relative)
            and not file_exception_allowed(text, "target-cfg")
        ):
            _rule(rules, "rust_target_cfg_outside_adapter")[relative] += target_count
        if (
            not platform_detail_allowed(relative)
            and not file_exception_allowed(text, "platform-detail")
        ):
            detail_count = sum(
                len(pattern.findall(text)) for pattern in platform_detail_patterns
            )
            if detail_count:
                _rule(rules, "rust_platform_details_outside_adapter")[relative] += detail_count
        command_count = len(tauri_command_pattern.findall(text))
        if command_count and "/app/commands/" not in f"/{relative}":
            _rule(rules, "rust_tauri_commands_outside_app")[relative] += command_count
        external_kill_count = sum(
            len(pattern.findall(text)) for pattern in external_group_kill_patterns
        )
        if external_kill_count:
            _rule(rules, "rust_external_group_kill_spawn")[relative] += external_kill_count
        for handler in tauri_handler_pattern.findall(text):
            for entry in re.findall(
                r"(?:^|,)\s*([A-Za-z_][A-Za-z0-9_:]*)\s*(?=,|$)", handler
            ):
                if not entry.startswith("commands::") and not entry.startswith(
                    "crate::app::commands::"
                ):
                    _rule(rules, "rust_tauri_handler_outside_app")[f"{relative}:{entry}"] += 1
    # The CLI crates reach the app through the pinvou3_lib surface only: no
    # direct foundation (deepseek_tui) or Tauri references, so the headless
    # build cannot silently couple to the GUI stack or skip the app's own
    # layering. Comment lines are ignored (docs may name the crates). The
    # `use`-statement patterns catch every import form (plain, `as`-aliased,
    # glob); the qualified-path patterns catch inline references.
    cli_reference_patterns = [
        re.compile(r"\bdeepseek_tui\s*::"),
        re.compile(r"\btauri\s*::\s*[A-Za-z_{]"),
        re.compile(r"\buse\s+(tauri|deepseek_tui)\s*(::|;|as\b)"),
    ]
    for path in source_files(root, "pinvou-cli/crates", {".rs"}):
        text = read_text(path)
        code_lines = "\n".join(
            line for line in text.splitlines() if not line.lstrip().startswith("//")
        )
        reference_count = sum(
            len(pattern.findall(code_lines)) for pattern in cli_reference_patterns
        )
        if reference_count:
            _rule(rules, "rust_cli_reaches_past_pinvou3_lib")[
                normalize(path, root)
            ] += reference_count

    cycles = strongly_connected_components(graph)
    for source_target, count in feature_edge_counts.items():
        source, target = source_target
        if any({source, target}.issubset(set(cycle)) for cycle in cycles):
            _rule(rules, "rust_cyclic_feature_dependencies")[f"{source}->{target}"] = count
    return rules, cycles


def scan_resources(root: Path) -> dict[str, Counter[str]]:
    rules = {"common_platform_binaries": Counter()}
    common_root = root / "pinvou3-app/src-tauri/resources/common"
    if not common_root.exists():
        return rules
    for path in common_root.rglob("*"):
        if not path.is_file():
            continue
        # Generated package-manager dependencies are ignored and never committed.
        # Packaging has its own lockfile/install contract for this directory.
        if "node_modules" in path.parts:
            continue
        try:
            magic = path.read_bytes()[:4]
        except OSError:
            continue
        if magic.startswith(b"MZ") or magic == b"\x7fELF":
            _rule(rules, "common_platform_binaries")[normalize(path, root)] += 1
    return rules


def current_state(root: Path) -> dict:
    frontend_rules = scan_frontend(root)
    rust_rules, cycles = scan_rust(root)
    resource_rules = scan_resources(root)
    rules = {**frontend_rules, **rust_rules, **resource_rules}
    serializable_rules = {
        name: dict(sorted(counts.items())) for name, counts in sorted(rules.items())
    }
    state = {
        "schema_version": SCHEMA_VERSION,
        "generated_from": git_head(root),
        "rules": serializable_rules,
        "rust_feature_cycles": cycles,
    }
    return state


def compare_counts(rule: str, current: dict[str, int], allowed: dict[str, int]) -> tuple[list[str], list[str]]:
    failures: list[str] = []
    progress: list[str] = []
    for key, count in sorted(current.items()):
        limit = allowed.get(key, 0)
        if count > limit:
            failures.append(f"{rule}: {key}: found {count}, baseline allows {limit}")
    for key, limit in sorted(allowed.items()):
        count = current.get(key, 0)
        if count < limit:
            progress.append(f"{rule}: {key}: reduced {limit} -> {count}")
    return failures, progress


def cycle_allowed(cycle: list[str], baseline_cycles: list[list[str]]) -> bool:
    current = set(cycle)
    if len(current) == 1:
        return any(current == set(allowed) for allowed in baseline_cycles)
    return any(current.issubset(set(allowed)) for allowed in baseline_cycles)


def load_retirement_ledger(root: Path) -> dict:
    """Load the append-only retirement ledger; a missing file is an empty one."""
    path = root / DEFAULT_RETIREMENTS
    if not path.exists():
        return {"schema_version": 1, "retirements": []}
    try:
        ledger = json.loads(read_text(path))
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError(f"invalid retirement ledger {path}: {error}") from error
    if (
        not isinstance(ledger, dict)
        or ledger.get("schema_version") != SCHEMA_VERSION
        or not isinstance(ledger.get("retirements"), list)
    ):
        raise ValueError(
            f"invalid retirement ledger {path}: expected schema_version "
            f"{SCHEMA_VERSION} and a retirements list"
        )
    for entry in ledger["retirements"]:
        if not isinstance(entry, dict) or not isinstance(entry.get("rule"), str) or not entry["rule"]:
            raise ValueError(
                f"invalid retirement ledger {path}: every entry needs a non-empty rule"
            )
        if "last_counts" not in entry:
            raise ValueError(
                f"invalid retirement ledger {path}: {entry.get('rule')!r}: "
                "missing last_counts (record the rule's last debt counts)"
            )
        counts = entry["last_counts"]
        if not isinstance(counts, dict) or not all(
            isinstance(key, str) and isinstance(value, int) for key, value in counts.items()
        ):
            raise ValueError(
                f"invalid retirement ledger {path}: {entry.get('rule')!r}: "
                "last_counts must map edge keys to integers"
            )
    return ledger


def retirement_failures(
    current_rules: dict,
    ledger: dict,
    retired: frozenset[str],
) -> list[str]:
    """Validate the retirement state in every direction it can drift.

    A rule still implemented must not be listed as retired (that would blind
    a live detector silently); every retirement must be recorded durably in
    the ledger with its last-recorded counts, because the frozenset line can
    be deleted in a later change with no trace; and a ledger record whose
    rule is absent from the scanner while its retirement marker is gone is a
    silently un-retired rule — the round-4 wholesale-removal bypass shape.
    """
    failures: list[str] = []
    rules = set(current_rules)
    recorded: dict[str, dict] = {}
    for entry in ledger.get("retirements", []):
        recorded[entry["rule"]] = entry.get("last_counts", {})
    live_retired = sorted(rules & set(retired))
    if live_retired:
        failures.append(
            "detection rule still implemented but listed in RETIRED_DETECTION_RULES "
            "(drop the retirement or remove the rule in the same reviewed change): "
            + ", ".join(live_retired)
        )
    unrecorded = sorted(set(retired) - set(recorded))
    if unrecorded:
        failures.append(
            "retirement without a record in the retirement ledger "
            f"({DEFAULT_RETIREMENTS.as_posix()}): " + ", ".join(unrecorded)
        )
    stale_records = sorted(rule for rule in recorded if rule in rules)
    if stale_records:
        failures.append(
            "retirement ledger records a rule the scanner still implements: "
            + ", ".join(stale_records)
        )
    unretired = sorted(rule for rule in recorded if rule not in retired and rule not in rules)
    if unretired:
        failures.append(
            "retired rule absent from the scanner but no longer listed in "
            "RETIRED_DETECTION_RULES (restore the rule, re-mark the retirement, "
            "or edit the ledger in a reviewed change): " + ", ".join(unretired)
        )
    return failures


def compare(current: dict, baseline: dict) -> tuple[list[str], list[str]]:
    if baseline.get("schema_version") != SCHEMA_VERSION:
        return [
            f"baseline schema mismatch: expected {SCHEMA_VERSION}, "
            f"found {baseline.get('schema_version')}"
        ], []
    failures: list[str] = []
    progress: list[str] = []
    current_rules = current.get("rules", {})
    baseline_rules = baseline.get("rules", {})
    for rule in sorted(set(current_rules) | set(baseline_rules)):
        rule_failures, rule_progress = compare_counts(
            rule, current_rules.get(rule, {}), baseline_rules.get(rule, {})
        )
        failures.extend(rule_failures)
        progress.extend(rule_progress)
    removed_rules = sorted(set(baseline_rules) - set(current_rules) - RETIRED_DETECTION_RULES)
    if removed_rules:
        failures.append(
            "detection rule removed from the scanner without retirement: "
            + ", ".join(removed_rules)
        )
    current_cycles = current.get("rust_feature_cycles", [])
    baseline_cycles = baseline.get("rust_feature_cycles", [])
    current_sets = [set(cycle) for cycle in current_cycles]
    baseline_sets = [set(cycle) for cycle in baseline_cycles]
    for cycle, current_set in zip(current_cycles, current_sets):
        if any(current_set == allowed for allowed in baseline_sets):
            continue
        if len(current_set) > 1 and any(current_set < allowed for allowed in baseline_sets):
            progress.append(f"rust_feature_cycles: cycle shrank to {', '.join(cycle)}")
        else:
            failures.append(f"rust_feature_cycles: new or expanded cycle: {' -> '.join(cycle)}")
    for cycle, baseline_set in zip(baseline_cycles, baseline_sets):
        if any(baseline_set == current_set for current_set in current_sets):
            continue
        if not any(current_set < baseline_set for current_set in current_sets):
            progress.append(f"rust_feature_cycles: removed cycle containing {', '.join(cycle)}")
    return failures, progress


def should_fail(failures: list[str], baseline_updates: list[str]) -> bool:
    return bool(failures or baseline_updates)


def compare_baseline_ratchet(
    candidate: dict,
    previous: dict,
    previous_state: dict | None = None,
) -> list[str]:
    """Reject baseline increases relative to the PR target branch.

    With ``previous_state`` (the target branch re-measured by this scanner)
    the ceiling for every allowance is the debt the target branch actually
    carries under the candidate's own rules: recording newly *visible* but
    pre-existing debt passes, permitting more than exists fails, and a
    baseline entry this scanner can no longer see fails closed. Without it
    the legacy baseline-to-baseline comparison applies.
    """
    failures: list[str] = []
    if previous.get("schema_version") != candidate.get("schema_version"):
        failures.append(
            "baseline schema changed; migrate the guard and baseline in an explicitly "
            "reviewed architecture change"
        )
        return failures
    previous_rules = previous.get("rules", {})
    measured_rules = (previous_state or {}).get("rules", {})
    # The previous baseline file is the only capability anchor here — the
    # target re-measurement runs under the same (candidate) scanner, so a
    # rule dropped from the scanner is invisible to it. Fail closed unless
    # the removal is explicitly retired (round-4 review MAJOR-1).
    removed_rules = sorted(
        set(previous_rules) - set(candidate.get("rules", {})) - RETIRED_DETECTION_RULES
    )
    if removed_rules:
        failures.append(
            "baseline ratchet: detection rule removed from the scanner without "
            "retirement: " + ", ".join(removed_rules)
        )
    for rule, candidate_counts in candidate.get("rules", {}).items():
        previous_counts = previous_rules.get(rule, {})
        state_counts = measured_rules.get(rule, {})
        for key, count in candidate_counts.items():
            if previous_state is not None:
                ceiling = state_counts.get(key, 0)
                detail = f"target branch carries {ceiling} under this scanner"
            else:
                ceiling = previous_counts.get(key, 0)
                detail = f"target branch baseline allows {ceiling}"
            if count > ceiling:
                failures.append(
                    f"baseline ratchet: {rule}: {key}: candidate allows {count}, "
                    f"{detail}"
                )
    baseline_cycles = previous.get("rust_feature_cycles", [])
    measured_cycles = (previous_state or {}).get("rust_feature_cycles")
    allowed_cycles = baseline_cycles if measured_cycles is None else measured_cycles
    for cycle in candidate.get("rust_feature_cycles", []):
        if not cycle_allowed(cycle, allowed_cycles):
            failures.append(
                "baseline ratchet: cycle is new or wider than target branch: "
                + " -> ".join(cycle)
            )
    return failures


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="repository root (defaults to the script's parent repository)",
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        default=DEFAULT_BASELINE,
        help="baseline path, relative to repository root by default",
    )
    parser.add_argument(
        "--print-current",
        action="store_true",
        help="print the current findings as baseline JSON without checking",
    )
    parser.add_argument(
        "--base-ref",
        help="also require the checked-in baseline to only permit debt the target "
        "branch itself carries (re-measured with this scanner)",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    root = args.root.resolve()
    try:
        state = current_state(root)
    except ValueError as error:
        # 扫描期完整性失败（round-9 评审：登记表删除了规则而写出场点
        # 仍在）以命名消息退出，不再裸 KeyError 栈回溯。
        print(f"architecture guard: {error}", file=sys.stderr)
        return 2
    if args.print_current:
        print(json.dumps(state, indent=2, ensure_ascii=False))
        return 0

    baseline_path = args.baseline
    if not baseline_path.is_absolute():
        baseline_path = root / baseline_path
    if not baseline_path.exists():
        print(f"architecture guard: baseline not found: {baseline_path}", file=sys.stderr)
        return 2
    try:
        baseline = json.loads(read_text(baseline_path))
    except (OSError, json.JSONDecodeError) as error:
        print(f"architecture guard: invalid baseline: {error}", file=sys.stderr)
        return 2
    try:
        ledger = load_retirement_ledger(root)
    except ValueError as error:
        print(f"architecture guard: {error}", file=sys.stderr)
        return 2

    failures, progress = compare(state, baseline)
    failures.extend(
        retirement_failures(state.get("rules", {}), ledger, RETIRED_DETECTION_RULES)
    )
    if args.base_ref:
        try:
            relative_baseline = baseline_path.resolve().relative_to(root)
            previous_baseline = baseline_from_git(root, args.base_ref, relative_baseline)
        except (ValueError, OSError) as error:
            print(f"architecture guard: cannot compare target baseline: {error}", file=sys.stderr)
            return 2
        if previous_baseline is None:
            # The ref lookup is keyed by the candidate's baseline path, so a
            # moved or renamed baseline file would read as "no baseline on
            # the target" and silently skip the ratchet — a same-change way
            # to legalize new debt. If the target branch still carries a
            # baseline at the default path, refuse instead of accepting the
            # move as an initial baseline (round-5 review minor 2).
            relocated = None
            if baseline_path != root / DEFAULT_BASELINE:
                try:
                    relocated = baseline_from_git(root, args.base_ref, DEFAULT_BASELINE)
                except (ValueError, OSError) as error:
                    print(
                        f"architecture guard: cannot inspect target baseline: {error}",
                        file=sys.stderr,
                    )
                    return 2
            if relocated is not None:
                print(
                    f"architecture guard: baseline moved away from {DEFAULT_BASELINE} "
                    f"while {args.base_ref} still carries a baseline there; the ratchet "
                    "does not treat this as an initial baseline",
                    file=sys.stderr,
                )
                return 2
            print(
                f"INFO: {args.base_ref} has no architecture baseline; accepting initial baseline"
            )
        else:
            try:
                previous_state = state_from_git(root, args.base_ref)
            except (ValueError, OSError) as error:
                print(
                    f"architecture guard: cannot re-measure target branch: {error}",
                    file=sys.stderr,
                )
                return 2
            failures.extend(
                compare_baseline_ratchet(baseline, previous_baseline, previous_state)
            )
    if should_fail(failures, progress):
        print("architecture guard failed:", file=sys.stderr)
        if failures:
            print("new architecture debt is not allowed:", file=sys.stderr)
            for message in failures:
                print(f"  - {message}", file=sys.stderr)
        if progress:
            print(
                "architecture debt decreased; tighten the matching baseline in this change:",
                file=sys.stderr,
            )
            for message in progress:
                print(f"  - {message}", file=sys.stderr)
        print(
            "Fix new violations. Lower/remove stale baseline entries when debt decreases. "
            "Increase a baseline only in a dedicated, reviewed architecture decision.",
            file=sys.stderr,
        )
        return 1
    print("architecture guard passed: no architecture debt increased")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
