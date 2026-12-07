"""Tests for rawio.py.

Requirement source: raw captures hold live tokens, so files must be written
owner-only (mode 0600) and atomically, and a damaged record must stop the
read with its line number instead of being skipped.
"""

import os
import stat
import tempfile
import unittest
from pathlib import Path

from rawio import Exchange, atomic_write_text, read_jsonl, write_jsonl


class RawIoTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_written_file_is_owner_only_and_reads_back(self) -> None:
        path = self.dir / "raw.jsonl"
        records = [Exchange(client="official", seq=0, method="GET", url="https://github.com/", status=200)]
        write_jsonl(path, records)
        self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
        self.assertEqual(read_jsonl(path), records)
        self.assertEqual(sorted(p.name for p in self.dir.iterdir()), ["raw.jsonl"])

    def test_failed_write_leaves_no_file_behind(self) -> None:
        path = self.dir / "raw.jsonl"
        with self.assertRaises(UnicodeEncodeError):
            atomic_write_text(path, "unpaired surrogate \ud800")
        self.assertEqual(list(self.dir.iterdir()), [])

    def test_damaged_record_is_refused_with_its_line_number(self) -> None:
        path = self.dir / "raw.jsonl"
        path.write_text('{"client": "official", "seq": 0, "method": "GET", "url": "u"}\n{broken\n', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, r"raw\.jsonl:2"):
            read_jsonl(path)

    def test_record_with_an_unknown_field_is_refused(self) -> None:
        path = self.dir / "raw.jsonl"
        path.write_text('{"client": "c", "seq": 0, "method": "GET", "url": "u", "extra": 1}\n', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, r"raw\.jsonl:1"):
            read_jsonl(path)


if __name__ == "__main__":
    unittest.main()
