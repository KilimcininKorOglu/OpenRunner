"""Tests for docker_parse.py.

Requirement source: the fixture keeps each recorded docker command whole, in
the order the sequence ran them: its arguments, both streams as printed and
its exit code.
"""

import json
import tempfile
import unittest
from pathlib import Path

import docker_parse


class CommandTest(unittest.TestCase):
    def test_each_command_keeps_arguments_output_and_exit_code(self) -> None:
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (directory / "01.args").write_text("docker\nnetwork\nrm\nnet\n", encoding="utf-8")
        (directory / "01.out").write_text("", encoding="utf-8")
        (directory / "01.err").write_text("Error response from daemon\n", encoding="utf-8")
        (directory / "01.code").write_text("1\n", encoding="utf-8")
        (line,) = map(json.loads, docker_parse.command_lines(directory))
        expected = {
            "step": 1,
            "args": ["docker", "network", "rm", "net"],
            "stdout": "",
            "stderr": "Error response from daemon\n",
            "code": 1,
        }
        self.assertEqual(line, expected)


if __name__ == "__main__":
    unittest.main()
