"""Run a Python MCP server with its managed dependency directory.

The parent command invokes this file with ``-I -S -B`` so ambient user-site,
PYTHONPATH, sitecustomize code, and bytecode writes cannot participate in the
managed server runtime.
"""

from __future__ import annotations

import os
import runpy
import sys
from pathlib import Path


def main() -> None:
    usage = (
        "usage: python_dependency_runner.py <site-packages> <server.py> [args...]"
        " | python_dependency_runner.py --dependency-roots <os.pathsep-joined roots> <server.py> [args...]"
    )
    arguments = sys.argv[1:]
    # Multi-root form: the pptx harness may pass several coherent
    # site-packages roots (dev machines with mixed user/system installs)
    # behind the explicit --dependency-roots flag, whose blob carries every
    # root and replaces the positional managed directory. The positional form
    # stays exactly one scalar root: the connector passes the relocated data
    # directory as a single argv entry, and a legal root may contain the
    # path-list separator, so splitting the positional value would corrupt
    # imports (the directory ``tools;a`` on Windows is one root, not two).
    dependency_roots: list[str] = []
    if arguments and arguments[0] == "--dependency-roots":
        if len(arguments) < 3:
            raise SystemExit(usage)
        dependency_roots = [entry for entry in arguments[1].split(os.pathsep) if entry]
        if not dependency_roots:
            raise SystemExit("--dependency-roots must carry at least one root.")
        server_script = arguments[2]
        forwarded = arguments[3:]
    else:
        if len(arguments) < 2:
            raise SystemExit(usage)
        dependency_roots = [arguments[0]]
        server_script = arguments[1]
        forwarded = arguments[2:]
    # The verified lock wins module-name collisions. The server directory stays
    # second so local sibling modules remain importable without letting an
    # unverified sibling shadow a managed dependency. The scalar managed root
    # is appended verbatim: no path-list splitting on the managed data
    # directory.
    server_directory = str(Path(server_script).resolve().parent)
    sys.path[:0] = [*dependency_roots, server_directory]
    sys.argv = [server_script, *forwarded]
    runpy.run_path(server_script, run_name="__main__")


if __name__ == "__main__":
    main()
