#!/usr/bin/env python3
"""Standalone regression checks for the shell transport and audio joining."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import tts_server  # noqa: E402


def shell_function(name):
    source = (ROOT / "speak.sh").read_text(encoding="utf-8")
    match = re.search(rf"(?ms)^{re.escape(name)}\(\) .*?^}}", source)
    if not match:
        raise AssertionError(f"could not extract {name} from speak.sh")
    return match.group(0)


class FakeArray:
    def __init__(self, values, dtype="float32"):
        self.values = list(values)
        self.dtype = dtype

    @property
    def size(self):
        return len(self.values)


class TransportRegression(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.python = shutil.which("python3")
        if not cls.python:
            raise unittest.SkipTest("python3 is required")
        cls.temp = tempfile.TemporaryDirectory()
        # Force the regex splitter so the test does not depend on pysbd being
        # installed in the developer's environment.
        Path(cls.temp.name, "pysbd.py").write_text(
            'raise ImportError("forced regex fallback")\n', encoding="utf-8"
        )
        script = Path(cls.temp.name, "transport.sh")
        functions = "\n".join(
            shell_function(name)
            for name in ("json_encode", "json_decode", "split_sentences")
        )
        script.write_text(
            functions
            + r'''
json_encode_only() { json_encode "$TEST_TEXT"; }
json_roundtrip() {
    local encoded
    encoded=$(json_encode "$TEST_TEXT")
    json_decode "$encoded"
    printf '%s' "$JSON_DECODED"
}
sentence_roundtrip() {
    local sentences sentence
    sentences=$(split_sentences "$TEST_TEXT")
    while IFS=$'\t' read -r _offset _length sentence; do
        case "$sentence" in
            $'\036'*)
                json_decode "${sentence:1}"
                sentence="$JSON_DECODED"
                ;;
        esac
        [ -z "$sentence" ] && continue
        printf '%s\037' "$sentence"
    done <<< "$sentences"
}
''',
            encoding="utf-8",
        )
        cls.script = script

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def run_bash(self, function, text, python=None):
        env = os.environ.copy()
        env.update(
            {
                "TEST_TEXT": text,
                "VENV_PYTHON": python or self.python,
                "PYTHONPATH": self.temp.name
                + os.pathsep
                + env.get("PYTHONPATH", ""),
            }
        )
        return subprocess.run(
            ["bash", "-c", 'source "$1"; "$2"', "bash", str(self.script), function],
            env=env,
            capture_output=True,
            check=True,
        ).stdout

    def test_json_controls_round_trip(self):
        text = "".join(chr(i) for i in range(1, 32)) + ' " \\ café 🎙'
        encoded = self.run_bash("json_encode_only", text)
        self.assertEqual(json.loads(encoded), text)
        self.assertEqual(self.run_bash("json_roundtrip", text).decode(), text)

    def test_multiline_sentence_transport(self):
        text = "First line\ncontinues here. Second sentence."
        actual = self.run_bash("sentence_roundtrip", text).decode()
        self.assertEqual(actual, "First line\ncontinues here.\x1fSecond sentence.\x1f")

    def test_forced_fallback_preserves_multiline_text(self):
        text = "first line\nsecond line"
        actual = self.run_bash(
            "sentence_roundtrip", text, python="/nonexistent/quoth-python"
        ).decode()
        self.assertEqual(actual, text + "\x1f")

    def test_segment_join_inserts_silence(self):
        fake_numpy = types.ModuleType("numpy")
        fake_numpy.zeros = lambda count, dtype: FakeArray([0] * count, dtype)

        def concatenate(chunks):
            values = []
            for chunk in chunks:
                values.extend(chunk.values)
            return FakeArray(values, chunks[0].dtype)

        fake_numpy.concatenate = concatenate
        segments = [FakeArray([1]), FakeArray([2])]
        with mock.patch.dict(sys.modules, {"numpy": fake_numpy}):
            audio, rate = tts_server._concatenate_with_pauses(
                segments, [1000, 1000], pause_ms=100
            )
        self.assertEqual(rate, 1000)
        self.assertEqual(audio.values, [1] + [0] * 100 + [2])


if __name__ == "__main__":
    unittest.main()
