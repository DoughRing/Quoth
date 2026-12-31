#!/usr/bin/env python3
"""Focused regressions for STT language forwarding and cleanup fallback."""

import json
from pathlib import Path
import sys
import threading
import types
import unittest
from collections import deque
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import stt_server  # noqa: E402


def _fake_mlx_modules():
    """Provide only the MLX surface used by transcribe()."""
    mlx = types.ModuleType("mlx")
    mlx.__path__ = []
    core = types.ModuleType("mlx.core")
    core.float32 = object()
    core.array = lambda value, dtype=None: value
    core.clear_cache = lambda: None
    mlx.core = core
    return {"mlx": mlx, "mlx.core": core}


class _KwargsOnlyModel:
    def __init__(self):
        self.kwargs = None

    def generate(self, audio, **kwargs):
        self.kwargs = kwargs
        return "transcript"


class _ExplicitLanguageModel:
    def __init__(self):
        self.language = None
        self.verbose = None

    def generate(self, audio, language=None, verbose=True):
        self.language = language
        self.verbose = verbose
        return "transcript"


class _NoLanguageModel:
    def __init__(self):
        self.verbose = None

    def generate(self, audio, verbose=False):
        self.verbose = verbose
        return "transcript"


class _FakeConnection:
    def __init__(self):
        self.replies = []
        self.closed = False

    def sendall(self, data):
        self.replies.append(json.loads(data.decode("utf-8")))

    def close(self):
        self.closed = True


class _FakeReader:
    def __init__(self, lines):
        self.lines = deque(lines)

    def readline(self):
        return self.lines.popleft() if self.lines else None


class LanguageForwardingTests(unittest.TestCase):
    def _transcribe(self, model, language):
        with mock.patch.dict(sys.modules, _fake_mlx_modules()), mock.patch.object(
            stt_server, "model", model
        ):
            return stt_server.transcribe(object(), language=language)

    def test_kwargs_only_model_receives_requested_language(self):
        model = _KwargsOnlyModel()
        self.assertEqual(self._transcribe(model, "fr"), "transcript")
        self.assertEqual(model.kwargs, {"language": "fr"})

    def test_explicit_language_model_keeps_existing_options(self):
        model = _ExplicitLanguageModel()
        self.assertEqual(self._transcribe(model, "de"), "transcript")
        self.assertEqual(model.language, "de")
        self.assertFalse(model.verbose)

    def test_model_without_language_or_kwargs_does_not_receive_language(self):
        model = _NoLanguageModel()
        self.assertEqual(self._transcribe(model, "es"), "transcript")
        self.assertFalse(model.verbose)

    def test_auto_language_is_not_forwarded_to_kwargs_only_model(self):
        model = _KwargsOnlyModel()
        self.assertEqual(self._transcribe(model, None), "transcript")
        self.assertEqual(model.kwargs, {})


class OuterCleanupFallbackTests(unittest.TestCase):
    def _clean(self, text):
        reader = _FakeReader([json.dumps({"cmd": "llm_clean", "text": text}).encode()])
        conn = _FakeConnection()
        with mock.patch.object(stt_server, "LineReader", return_value=reader), mock.patch.object(
            stt_server, "shutdown_event", threading.Event()
        ), mock.patch.object(stt_server, "log"), mock.patch.object(
            stt_server, "_clear_mlx_cache"
        ), mock.patch.object(
            stt_server.stt_clean, "clean_dictation", side_effect=RuntimeError("unavailable")
        ):
            stt_server.handle_client(conn)
        return conn

    def test_exception_fallback_preserves_filler_only_input(self):
        conn = self._clean("uh")
        self.assertEqual(
            conn.replies,
            [{"type": "cleaned", "text": "uh", "error": "RuntimeError: unavailable"}],
        )
        self.assertTrue(conn.closed)

    def test_exception_fallback_still_cleans_text_with_content(self):
        conn = self._clean("Uh, hello.")
        self.assertEqual(conn.replies[0]["text"], "Hello.")
        self.assertIn("error", conn.replies[0])


class AutomaticCleanupTests(unittest.TestCase):
    def test_final_pass_forwards_cleanup_model(self):
        class FakeSession:
            clean_fillers = False
            ai_cleanup = True
            cleanup_model = "custom-cleanup-model"
            language = None

            def snapshot(self):
                return ([object()], 16000, 16000)

        with mock.patch.object(stt_server, "model_sample_rate", return_value=16000), mock.patch.object(
            stt_server, "to_model_audio", return_value=object()
        ), mock.patch.object(stt_server, "transcribe", return_value="Uh, hello."), mock.patch.object(
            stt_server, "_clear_mlx_cache"
        ), mock.patch.object(
            stt_server.stt_clean, "clean_dictation", return_value="Hello."
        ) as clean:
            raw, text, error = stt_server.finalize_session(FakeSession())

        self.assertIsNone(error)
        self.assertEqual(raw, "Uh, hello.")
        self.assertEqual(text, "Hello.")
        clean.assert_called_once_with("Uh, hello.", model_id="custom-cleanup-model")

    def test_filler_only_transcript_survives_deterministic_cleanup(self):
        class FakeSession:
            clean_fillers = True
            ai_cleanup = False
            cleanup_model = None
            language = None

            def snapshot(self):
                return ([object()], 16000, 16000)

        with mock.patch.object(stt_server, "model_sample_rate", return_value=16000), mock.patch.object(
            stt_server, "to_model_audio", return_value=object()
        ), mock.patch.object(stt_server, "transcribe", return_value="uh"), mock.patch.object(
            stt_server, "_clear_mlx_cache"
        ):
            raw, text, error = stt_server.finalize_session(FakeSession())

        self.assertIsNone(error)
        self.assertEqual(raw, "uh")
        self.assertEqual(text, "uh")

    def test_llm_clean_forwards_requested_model(self):
        reader = _FakeReader([
            json.dumps({"cmd": "llm_clean", "text": "hello", "model": "custom-model"}).encode()
        ])
        conn = _FakeConnection()
        with mock.patch.object(stt_server, "LineReader", return_value=reader), mock.patch.object(
            stt_server, "shutdown_event", threading.Event()
        ), mock.patch.object(stt_server, "log"), mock.patch.object(
            stt_server, "_clear_mlx_cache"
        ), mock.patch.object(stt_server.stt_clean, "last_error", None), mock.patch.object(
            stt_server.stt_clean, "clean_dictation", return_value="Hello."
        ) as clean:
            stt_server.handle_client(conn)

        clean.assert_called_once_with("hello", vocab=None, model_id="custom-model")
        self.assertEqual(conn.replies, [{"type": "cleaned", "text": "Hello."}])


if __name__ == "__main__":
    unittest.main()
