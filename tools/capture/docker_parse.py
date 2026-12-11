"""Turn a `docker_sequence.sh` directory into the Docker command fixture.

    uv run python docker_parse.py DIRECTORY OUTPUT_DIRECTORY

`commands.jsonl` holds one docker command per line: its arguments, standard
output, standard error and exit code.
"""

import json
import os
import sys
from pathlib import Path


def command_lines(directory: Path) -> list[str]:
    lines = []
    for args in sorted(directory.glob("[0-9][0-9].args")):
        stem = args.with_suffix("")
        command = {
            "step": int(stem.name),
            "args": args.read_text(encoding="utf-8").splitlines(),
            "stdout": stem.with_suffix(".out").read_text(encoding="utf-8"),
            "stderr": stem.with_suffix(".err").read_text(encoding="utf-8"),
            "code": int(stem.with_suffix(".code").read_text(encoding="utf-8")),
        }
        lines.append(json.dumps(command, sort_keys=True))
    return lines


def write_atomic(path: Path, lines: list[str]) -> None:
    temporary = path.with_name(path.name + ".tmp")
    with temporary.open("w", encoding="utf-8") as file:
        file.write("\n".join(lines) + "\n")
        file.flush()
        os.fsync(file.fileno())
    temporary.replace(path)


def main(directory: Path, output: Path) -> None:
    write_atomic(output / "commands.jsonl", command_lines(directory))


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(Path(sys.argv[1]), Path(sys.argv[2]))
