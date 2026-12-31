#!/usr/bin/env python3
"""Focused, non-destructive regressions for the Python STT helpers."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import types
import unittest
from collections import deque
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import stt_clean  # noqa: E402
import stt_server  # noqa: E402
import tts_server  # noqa: E402


def _fake_mlx_modules(output=""):
    """Provide the small MLX surface used by clean_dictation's fallback path."""
    mlx_lm = types.ModuleType("mlx_lm")
    mlx_lm.__path__ = []
    mlx_lm.generate = lambda *args, **kwargs: output
    sample_utils = types.ModuleType("mlx_lm.sample_utils")
    sample_utils.make_sampler = lambda **kwargs: object()
    mlx_lm.sample_utils = sample_utils

    mlx = types.ModuleType("mlx")
    mlx.__path__ = []
    core = types.ModuleType("mlx.core")
    core.clear_cache = lambda: None
    mlx.core = core
    return {
        "mlx_lm": mlx_lm,
        "mlx_lm.sample_utils": sample_utils,
        "mlx": mlx,
        "mlx.core": core,
    }


class _FakeConnection:
    def __init__(self):
        self.replies = []
        self.closed = False

    def sendall(self, data):
        self.replies.append(json.loads(data.decode("utf-8")))

    def close(self):
        self.closed = True


class _FakeReader:
    def __init__(self, lines, drained=()):
        self.lines = deque(lines)
        self.drained_lines = deque(drained)

    def readline(self):
        return self.lines.popleft() if self.lines else None

    def drain(self):
        lines = list(self.drained_lines)
        self.drained_lines.clear()
        return lines


class _FakeSession:
    def __init__(self, *args, **kwargs):
        pass

    def append_audio(self, pcm, sample_rate):
        pass

    def partial_due(self):
        return True

    def duration(self):
        return 0.0


class CleanDictationFallbackTests(unittest.TestCase):
    def test_exception_fallback_preserves_filler_only_input(self):
        with mock.patch.dict(sys.modules, _fake_mlx_modules()), mock.patch.object(
            stt_clean, "load_model", side_effect=RuntimeError("model unavailable")
        ):
            self.assertEqual(stt_clean.clean_dictation("uh"), "uh")
        self.assertIn("RuntimeError", stt_clean.last_error)

    def test_sanity_guard_fallback_preserves_filler_only_input(self):
        with mock.patch.dict(sys.modules, _fake_mlx_modules(output="")), mock.patch.object(
            stt_clean, "load_model", return_value=(object(), object())
        ), mock.patch.object(stt_clean, "_render_prompt", return_value="prompt"):
            self.assertEqual(stt_clean.clean_dictation("uh"), "uh")
        self.assertIn("sanity guard", stt_clean.last_error)


class DrainedMessageTests(unittest.TestCase):
    def test_malformed_json_drained_during_audio_returns_protocol_error(self):
        reader = _FakeReader(
            [b'{"cmd":"start"}', b'{"cmd":"audio"}'],
            drained=[b"{not valid json"],
        )
        conn = _FakeConnection()
        with mock.patch.object(stt_server, "LineReader", return_value=reader), mock.patch.object(
            stt_server, "Session", _FakeSession
        ), mock.patch.object(stt_server, "ensure_model"), mock.patch.object(
            stt_server, "model_sample_rate", return_value=16000
        ), mock.patch.object(stt_server, "run_partial"), mock.patch.object(
            stt_server, "log"
        ), mock.patch.object(stt_server, "_clear_mlx_cache"), mock.patch.object(
            stt_server, "_session_started"
        ), mock.patch.object(stt_server, "_session_ended"), mock.patch.object(
            stt_server, "shutdown_event", threading.Event()
        ):
            stt_server.handle_client(conn)

        errors = [reply for reply in conn.replies if reply.get("type") == "error"]
        self.assertEqual(len(errors), 1)
        self.assertTrue(errors[0]["message"].startswith("invalid JSON:"))


class DaemonRaceTests(unittest.TestCase):
    def test_accept_holds_the_shutdown_lock_through_registration(self):
        class LockCheckingSocket:
            def __init__(self, connection):
                self.connection = connection
                self.lock_held_during_accept = False

            def accept(self):
                acquired = tts_server.client_accept_lock.acquire(blocking=False)
                self.lock_held_during_accept = not acquired
                if acquired:
                    tts_server.client_accept_lock.release()
                return self.connection, None

        connection = object()
        fake_socket = LockCheckingSocket(connection)
        with mock.patch.object(tts_server, "server_socket", fake_socket), mock.patch.object(
            tts_server, "shutdown_event", threading.Event()
        ), mock.patch.object(tts_server, "active_clients", 0):
            accepted = tts_server._accept_client()
            self.assertEqual(tts_server.active_clients, 1)

        self.assertIs(accepted, connection)
        self.assertTrue(fake_socket.lock_held_during_accept)


class DataDirectoryTests(unittest.TestCase):
    def test_tts_server_honors_quoth_data_dir(self):
        with tempfile.TemporaryDirectory() as temp:
            override = os.path.join(temp, "custom tts data")
            script = (
                "import json, tts_server; "
                "print(json.dumps({"
                "'data': tts_server.DATA_DIR, "
                "'socket': tts_server.SOCKET_PATH, "
                "'pid': tts_server.PID_FILE, "
                "'lock': tts_server.LOCK_FILE, "
                "'log': tts_server.LOG_FILE, "
                "'fatal': tts_server.FATAL_FILE}))"
            )
            env = os.environ.copy()
            env.pop("TTS_SOCK", None)
            env.pop("TTS_FATAL_FILE", None)
            env["QUOTH_DATA_DIR"] = override
            env["PYTHONPATH"] = str(ROOT) + os.pathsep + env.get("PYTHONPATH", "")
            result = subprocess.run(
                [sys.executable, "-c", script],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            paths = json.loads(result.stdout)

        self.assertEqual(paths["data"], override)
        for key, filename in (
            ("socket", "tts.sock"),
            ("pid", "tts_server.pid"),
            ("lock", "tts_server.lock"),
            ("log", "tts.log"),
            ("fatal", "tts_fatal"),
        ):
            self.assertEqual(paths[key], os.path.join(override, filename))

    def test_tts_server_honors_tts_sock_override(self):
        with tempfile.TemporaryDirectory() as temp:
            override = os.path.join(temp, "custom socket", "tts.sock")
            env = os.environ.copy()
            env["TTS_SOCK"] = override
            env["PYTHONPATH"] = str(ROOT) + os.pathsep + env.get("PYTHONPATH", "")
            result = subprocess.run(
                [sys.executable, "-c", "import tts_server; print(tts_server.SOCKET_PATH)"],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip(), override)

    def test_stt_server_honors_quoth_data_dir(self):
        with tempfile.TemporaryDirectory() as temp:
            override = os.path.join(temp, "custom data")
            script = (
                "import json, stt_server; "
                "print(json.dumps({"
                "'data': stt_server.DATA_DIR, "
                "'socket': stt_server.SOCKET_PATH, "
                "'pid': stt_server.PID_FILE, "
                "'lock': stt_server.LOCK_FILE, "
                "'log': stt_server.LOG_FILE}))"
            )
            env = os.environ.copy()
            env.pop("TTS_SOCK", None)
            env.pop("TTS_FATAL_FILE", None)
            env["QUOTH_DATA_DIR"] = override
            env["PYTHONPATH"] = str(ROOT) + os.pathsep + env.get("PYTHONPATH", "")
            result = subprocess.run(
                [sys.executable, "-c", script],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            paths = json.loads(result.stdout)

        self.assertEqual(paths["data"], override)
        for key, filename in (
            ("socket", "stt.sock"),
            ("pid", "stt_server.pid"),
            ("lock", "stt_server.lock"),
            ("log", "stt.log"),
        ):
            self.assertEqual(paths[key], os.path.join(override, filename))


if __name__ == "__main__":
    unittest.main()
