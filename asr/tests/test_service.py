import io
import json
import logging
import os
import socket
import struct
import tempfile
import threading
import time
import tomllib
import unittest
from pathlib import Path
from unittest import mock

from tunel_asr.backend import Hypothesis, Segment
from tunel_asr.protocol import read_packet, write_packet
from tunel_asr.service import AsrService, SocketPathError, default_model_lock


class ImmediateWorker:
    def transcribe(self, pcm, context, final, cancel):
        return Hypothesis("heard", (Segment(0, len(pcm) // 32, "heard"),))
    def abort(self): pass
    def unload_if_idle(self): return False
    def close(self): pass


class HungWorker(ImmediateWorker):
    def __init__(self):
        self.started = threading.Event(); self.aborted = threading.Event()
    def transcribe(self, pcm, context, final, cancel):
        self.started.set(); self.aborted.wait(2)
        from tunel_asr.worker import WorkerCrashed
        raise WorkerCrashed("fixed")
    def abort(self): self.aborted.set()


def start_header(ingress="a"):
    return {"op": "start", "ingress_id": ingress,
            "audio_format": "pcm_s16le_16khz_mono", "language": "en",
            "left_context": "private left", "right_context": "private right",
            "vocabulary": ["private-term"]}


def packet_bytes(header, body=b""):
    wire = io.BytesIO(); write_packet(wire, header, body); return wire.getvalue()


def drip(socket_, wire, interval):
    try:
        for byte in wire:
            socket_.sendall(bytes([byte]))
            time.sleep(interval)
    except OSError:
        pass


class ServiceTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.path = Path(self.temp.name) / "asr.sock"
        self.service = AsrService(self.path, ImmediateWorker())
        self.thread = threading.Thread(target=self.service.serve, daemon=True)
        self.thread.start()
        self.assertTrue(self.service.ready.wait(2))

    def tearDown(self):
        self.service.shutdown(); self.thread.join(2); self.temp.cleanup()

    def connect(self):
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); client.connect(str(self.path))
        return client, client.makefile("rwb", buffering=0)

    def test_busy_second_connection_and_eof_releases_admission(self):
        first, a = self.connect(); write_packet(a, start_header("one"))
        deadline = time.monotonic() + 2
        while not self.service.active and time.monotonic() < deadline: time.sleep(.005)
        self.assertTrue(self.service.active, "the first connection never won admission")
        second, b = self.connect(); write_packet(b, start_header("two"))
        event, body = read_packet(b, validate="event")
        self.assertEqual(event, {"op": "failed", "ingress_id": "two",
                                 "stage": "admission", "reason": "busy"})
        self.assertEqual(body, b"")
        b.close(); second.close(); a.close(); first.close()
        deadline = time.monotonic() + 2
        while self.service.active and time.monotonic() < deadline: time.sleep(.005)
        self.assertFalse(self.service.active)
        third, c = self.connect(); write_packet(c, start_header("three")); third.close()

    def test_wrong_ingress_or_sequence_closes_without_echo_or_file(self):
        with self.assertLogs("tunel_asr", logging.WARNING) as captured:
            client, stream = self.connect(); write_packet(stream, start_header("fixed"))
            write_packet(stream, {"op": "append", "ingress_id": "other", "chunk_seq": 0}, b"\0\0")
            client.settimeout(1)
            self.assertEqual(client.recv(1), b"")
            self.assertEqual(list(Path(self.temp.name).iterdir()), [self.path])
            client.close()
        self.assertEqual(captured.output, ["WARNING:tunel_asr:dictation request refused"])


    def test_final_result_uses_whole_span_and_socket_is_owner_only(self):
        client, stream = self.connect(); write_packet(stream, start_header("fixed"))
        write_packet(stream, {"op": "append", "ingress_id": "fixed", "chunk_seq": 0}, b"\0\0" * 8)
        write_packet(stream, {"op": "finish", "ingress_id": "fixed"})
        event, _ = read_packet(stream, validate="event")
        self.assertEqual(event, {"op": "final", "ingress_id": "fixed", "revision": 1, "text": "heard"})
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
        client.close()


class SocketSafetyTest(unittest.TestCase):
    def test_concurrent_cleanup_is_idempotent(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "asr.sock"
            service = AsrService(path, ImmediateWorker())
            service.bind()
            original_unlink = Path.unlink
            both_unlinking = threading.Barrier(2)
            unlink_calls = []
            errors = []

            def synchronized_unlink(target, *args, **kwargs):
                unlink_calls.append(target)
                try:
                    both_unlinking.wait(timeout=.2)
                except threading.BrokenBarrierError:
                    pass
                return original_unlink(target, *args, **kwargs)

            def cleanup():
                try:
                    service._cleanup_socket()
                except BaseException as error:
                    errors.append(error)

            with mock.patch.object(Path, "unlink", synchronized_unlink):
                threads = [threading.Thread(target=cleanup) for _ in range(2)]
                for thread in threads: thread.start()
                for thread in threads: thread.join(1)

            service.shutdown()
            self.assertFalse(any(thread.is_alive() for thread in threads))
            self.assertEqual(errors, [])
            self.assertEqual(len(unlink_calls), 1)
            self.assertFalse(path.exists())

    def test_cleanup_does_not_remove_replacement_path(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "asr.sock"
            service = AsrService(path, ImmediateWorker())
            service.bind()
            path.unlink()
            path.write_text("replacement")

            service._cleanup_socket()
            service.shutdown()

            self.assertEqual(path.read_text(), "replacement")

    def run_hung_terminal(self, terminal_header=None, raw=None, terminal_body=b""):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "asr.sock"; worker = HungWorker()
            service = AsrService(path, worker, final_timeout=1)
            thread = threading.Thread(target=service.serve, daemon=True); thread.start()
            self.assertTrue(service.ready.wait(2))
            client = socket.socket(socket.AF_UNIX); client.connect(str(path))
            stream = client.makefile("rwb", buffering=0)
            write_packet(stream, start_header("terminal"))
            write_packet(stream, {"op": "append", "ingress_id": "terminal", "chunk_seq": 0}, b"\0\0")
            write_packet(stream, {"op": "finish", "ingress_id": "terminal"})
            self.assertTrue(worker.started.wait(1))
            if raw is not None:
                client.sendall(raw)
            else:
                write_packet(stream, terminal_header, terminal_body)
            client.shutdown(socket.SHUT_WR)
            self.assertTrue(worker.aborted.wait(1), "post-Finish input must promptly abort")
            stream.close(); client.close(); service.shutdown(); thread.join(2)
            self.assertFalse(thread.is_alive())

    def test_matching_cancel_after_finish_is_consumed_and_aborts(self):
        self.run_hung_terminal({"op": "cancel", "ingress_id": "terminal"})

    def test_non_cancel_or_malformed_packet_after_finish_fails_closed(self):
        oversized = json.dumps({
            "header": {"op": "append", "ingress_id": "terminal", "chunk_seq": 1},
            "body_len": 65537,
        }, separators=(",", ":")).encode()
        cases = [
            ({"op": "cancel", "ingress_id": "wrong"}, None, b""),
            ({"op": "append", "ingress_id": "terminal", "chunk_seq": 1}, None, b"\0\0"),
            ({"op": "finish", "ingress_id": "terminal"}, None, b""),
            (None, b"\x00\x00\x00\x08{", b""),
            (None, (49153).to_bytes(4, "big"), b""),
            (None, struct.pack(">I", len(oversized)) + oversized, b""),
        ]
        for header, raw, body in cases:
            with self.subTest(header=header, raw=raw):
                self.run_hung_terminal(header, raw, body)

    def test_refuses_regular_or_live_path_and_removes_only_owned_inode(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "asr.sock"; path.write_text("do not delete")
            with self.assertRaises(SocketPathError): AsrService(path, ImmediateWorker()).bind()
            self.assertEqual(path.read_text(), "do not delete")

    def test_final_deadline_aborts_hung_inference_with_fixed_timeout(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "asr.sock"; worker = HungWorker()
            service = AsrService(path, worker, final_timeout=.05)
            thread = threading.Thread(target=service.serve, daemon=True); thread.start()
            self.assertTrue(service.ready.wait(2))
            client = socket.socket(socket.AF_UNIX); client.connect(str(path))
            stream = client.makefile("rwb", buffering=0)
            write_packet(stream, start_header("deadline"))
            write_packet(stream, {"op": "append", "ingress_id": "deadline", "chunk_seq": 0}, b"\0\0")
            write_packet(stream, {"op": "finish", "ingress_id": "deadline"})
            event, _ = read_packet(stream, validate="event")
            self.assertEqual(event, {"op": "failed", "ingress_id": "deadline",
                                     "stage": "final", "reason": "timeout"})
            self.assertTrue(worker.aborted.is_set())
            stream.close(); client.close(); service.shutdown(); thread.join(2)

    def test_connection_close_aborts_hung_inference(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "asr.sock"; worker = HungWorker()
            service = AsrService(path, worker, final_timeout=1)
            thread = threading.Thread(target=service.serve, daemon=True); thread.start()
            self.assertTrue(service.ready.wait(2))
            client = socket.socket(socket.AF_UNIX); client.connect(str(path))
            stream = client.makefile("rwb", buffering=0)
            write_packet(stream, start_header("closed"))
            write_packet(stream, {"op": "append", "ingress_id": "closed", "chunk_seq": 0}, b"\0\0")
            write_packet(stream, {"op": "finish", "ingress_id": "closed"})
            self.assertTrue(worker.started.wait(1))
            client.shutdown(socket.SHUT_RDWR); stream.close(); client.close()
            self.assertTrue(worker.aborted.wait(1))
            service.shutdown(); thread.join(2)

    def test_pre_start_clients_are_bounded_expire_and_release_for_valid_request(self):
        with self.assertLogs("tunel_asr", logging.WARNING) as captured:
            with tempfile.TemporaryDirectory() as temp:
                path = Path(temp) / "asr.sock"
                service = AsrService(path, ImmediateWorker(), prestart_limit=2,
                                     start_timeout=.05)
                thread = threading.Thread(target=service.serve, daemon=True); thread.start()
                self.assertTrue(service.ready.wait(2))
                stalled = []
                for _ in range(12):
                    client = socket.socket(socket.AF_UNIX); client.connect(str(path)); stalled.append(client)
                deadline = time.monotonic() + 1
                while service.handler_count < 2 and time.monotonic() < deadline: time.sleep(.005)
                self.assertLessEqual(service.handler_count, 2)
                deadline = time.monotonic() + 1
                while service.handler_count and time.monotonic() < deadline: time.sleep(.005)
                self.assertEqual(service.handler_count, 0)
                valid = socket.socket(socket.AF_UNIX); valid.connect(str(path))
                stream = valid.makefile("rwb", buffering=0)
                write_packet(stream, start_header("valid"))
                write_packet(stream, {"op": "append", "ingress_id": "valid", "chunk_seq": 0}, b"\0\0")
                write_packet(stream, {"op": "finish", "ingress_id": "valid"})
                event, _ = read_packet(stream, validate="event")
                self.assertEqual(event["op"], "final")
                for client in stalled: client.close()
                stream.close(); valid.close(); service.shutdown(); thread.join(2)
                self.assertFalse(thread.is_alive()); self.assertEqual(service.handler_count, 0)
        self.assertGreaterEqual(len(captured.output), 1)
        self.assertTrue(all(line == "WARNING:tunel_asr:dictation request refused"
                            for line in captured.output), captured.output)


    def test_pre_start_slow_drip_cannot_refresh_absolute_deadline(self):
        with self.assertLogs("tunel_asr", logging.WARNING) as captured:
            with tempfile.TemporaryDirectory() as temp:
                path = Path(temp) / "asr.sock"
                service = AsrService(path, ImmediateWorker(), prestart_limit=1,
                                     start_timeout=.12)
                thread = threading.Thread(target=service.serve, daemon=True); thread.start()
                self.assertTrue(service.ready.wait(2))
                stalled = socket.socket(socket.AF_UNIX); stalled.connect(str(path))
                deadline = time.monotonic() + .5
                while service.handler_count != 1 and time.monotonic() < deadline:
                    time.sleep(.005)
                self.assertEqual(service.handler_count, 1)
                sender = threading.Thread(target=drip,
                    args=(stalled, packet_bytes(start_header("drip")), .04), daemon=True)
                started = time.monotonic(); sender.start()
                deadline = started + .6
                while service.handler_count and time.monotonic() < deadline: time.sleep(.005)
                self.assertEqual(service.handler_count, 0)
                self.assertLess(time.monotonic() - started, .5)
                stalled.close()

                valid = socket.socket(socket.AF_UNIX); valid.connect(str(path))
                stream = valid.makefile("rwb", buffering=0)
                write_packet(stream, start_header("after-drip"))
                write_packet(stream, {"op": "append", "ingress_id": "after-drip", "chunk_seq": 0}, b"\0\0")
                write_packet(stream, {"op": "finish", "ingress_id": "after-drip"})
                event, _ = read_packet(stream, validate="event")
                self.assertEqual(event["op"], "final")
                stream.close(); valid.close(); service.shutdown(); thread.join(2)
        self.assertEqual(captured.output, ["WARNING:tunel_asr:dictation request refused"])


    def test_post_finish_slow_drip_cannot_outlive_final_deadline(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "asr.sock"; worker = HungWorker()
            service = AsrService(path, worker, final_timeout=.12)
            thread = threading.Thread(target=service.serve, daemon=True); thread.start()
            self.assertTrue(service.ready.wait(2))
            client = socket.socket(socket.AF_UNIX); client.connect(str(path))
            stream = client.makefile("rwb", buffering=0)
            write_packet(stream, start_header("final-drip"))
            write_packet(stream, {"op": "append", "ingress_id": "final-drip", "chunk_seq": 0}, b"\0\0")
            write_packet(stream, {"op": "finish", "ingress_id": "final-drip"})
            self.assertTrue(worker.started.wait(1))
            sender = threading.Thread(target=drip, args=(client, packet_bytes(
                {"op": "cancel", "ingress_id": "final-drip"}), .04), daemon=True)
            started = time.monotonic(); sender.start()
            self.assertTrue(worker.aborted.wait(.5))
            self.assertLess(time.monotonic() - started, .45)
            deadline = time.monotonic() + .5
            while service.handler_count and time.monotonic() < deadline: time.sleep(.005)
            self.assertEqual(service.handler_count, 0)
            stream.close(); client.close()

            next_client = socket.socket(socket.AF_UNIX); next_client.connect(str(path))
            next_stream = next_client.makefile("rwb", buffering=0)
            write_packet(next_stream, start_header("after-final-drip"))
            write_packet(next_stream, {
                "op": "append", "ingress_id": "after-final-drip", "chunk_seq": 0
            }, b"\0\0")
            write_packet(next_stream, {"op": "finish", "ingress_id": "after-final-drip"})
            event, _ = read_packet(next_stream, validate="event")
            self.assertEqual(event, {
                "op": "failed", "ingress_id": "after-final-drip",
                "stage": "final", "reason": "unavailable",
            })
            next_stream.close(); next_client.close()
            service.shutdown(); thread.join(2)

    def test_default_model_lock_uses_installed_share_path(self):
        with tempfile.TemporaryDirectory() as temp:
            expected = Path(temp) / "share/tunel-asr/model.lock.json"
            expected.parent.mkdir(parents=True); expected.write_text("{}")
            self.assertEqual(default_model_lock(Path(temp)), expected)
        project = tomllib.loads((Path(__file__).parents[1] / "pyproject.toml").read_text())
        self.assertEqual(project["tool"]["setuptools"]["data-files"]["share/tunel-asr"],
                         ["model.lock.json"])


if __name__ == "__main__": unittest.main()
