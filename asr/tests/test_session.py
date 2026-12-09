import logging
import threading
import time
import unittest
from unittest import mock

from tunel_asr.backend import BackendCapabilities, DecodeContext, Hypothesis, Segment
from tunel_asr.session import ProgressiveSession, join_overlap
from tunel_asr.worker import WorkerCrashed, WorkerSupervisor


class ControlledWorker:
    def __init__(self):
        self.calls = []
        self.started = threading.Event()
        self.release = threading.Event()
        self.killed = False

    def transcribe(self, pcm, context, final, cancel):
        self.calls.append((len(pcm), final))
        self.started.set()
        self.release.wait(1)
        if cancel.is_set():
            raise WorkerCrashed("cancelled")
        millis = len(pcm) // 32
        return Hypothesis("one two", (Segment(0, millis, "one two"),))

    def abort(self):
        self.killed = True
        self.release.set()


class ScriptedWorker:
    def __init__(self, hypotheses):
        self.hypotheses = iter(hypotheses)
        self.calls = []
        self.condition = threading.Condition()
    def transcribe(self, pcm, context, final, cancel):
        with self.condition:
            self.calls.append((bytes(pcm), final))
            self.condition.notify_all()
        return next(self.hypotheses)
    def abort(self): pass
    def wait_calls(self, count):
        with self.condition:
            return self.condition.wait_for(lambda: len(self.calls) >= count, timeout=1)


def child_backend_factory(mode="ok"):
    class Backend:
        def capabilities(self):
            return BackendCapabilities("en", True, True, True)

        def transcribe(self, pcm, context, final):
            if mode == "hang":
                time.sleep(30)
            if mode == "crash":
                raise RuntimeError("private transcript must not escape")
            if mode == "malformed":
                return {"text": "not a bounded hypothesis"}
            return Hypothesis("heard", (Segment(0, len(pcm) // 32, "heard"),))
    return Backend()


class SessionTest(unittest.TestCase):
    def start_session(self, worker, events):
        session = ProgressiveSession(worker, events.append, partial_min_ms=2000, overlap_ms=500)
        session.start("ingress", DecodeContext("left", "right", ("term",)))
        return session

    def test_collapses_partial_watermarks_and_gives_finish_priority(self):
        worker = ControlledWorker(); events = []
        session = self.start_session(worker, events)
        session.append(0, b"\0\0" * 32000)  # 2 seconds
        self.assertTrue(worker.started.wait(1))
        session.append(1, b"\0\0" * 8000)
        session.append(2, b"\0\0" * 8000)
        session.finish()
        worker.release.set()
        self.assertTrue(session.done.wait(2))
        self.assertEqual(worker.calls, [(64000, False), (96000, True)])
        self.assertEqual([e["op"] for e in events], ["partial", "final"])
        self.assertEqual([e["revision"] for e in events], [1, 2])
        self.assertEqual(events[0]["audio_through_ms"], 2000)

    def test_cancel_during_inference_aborts_and_releases_audio(self):
        worker = ControlledWorker(); events = []
        session = self.start_session(worker, events)
        session.append(0, b"\0\0" * 32000)
        self.assertTrue(worker.started.wait(1))
        session.cancel()
        self.assertTrue(worker.killed)
        self.assertTrue(session.done.wait(1))
        self.assertEqual(session.retained_audio_bytes, 0)

    def test_final_no_speech_is_fixed_failure_and_logs_do_not_contain_text(self):
        class Silent(ControlledWorker):
            def transcribe(self, pcm, context, final, cancel):
                return Hypothesis("", ())
        events = []; session = self.start_session(Silent(), events)
        session.append(0, b"\0\0" * 160)
        session.finish(); self.assertTrue(session.done.wait(1))
        self.assertEqual(events[-1], {"op": "failed", "ingress_id": "ingress",
                                     "stage": "final", "reason": "no_speech"})

    def test_overlap_stabilizes_only_agreeing_segments_behind_boundary(self):
        session = ProgressiveSession(ControlledWorker(), lambda event: None, overlap_ms=500)
        a = Hypothesis("alpha beta", (Segment(0, 500, "alpha"), Segment(500, 1900, " beta")))
        b = Hypothesis("alpha better", (Segment(0, 500, "alpha"), Segment(500, 2300, " better")))
        self.assertEqual(session.stabilize(a, 2000), "alpha beta")
        self.assertEqual(session.stabilize(b, 2400), "alpha better")
        self.assertEqual(session.stable_text, "alpha")

    def test_a_segment_straddling_the_boundary_does_not_repeat_stable_words(self):
        # Whisper segments span several words. A later decode that starts in
        # the overlap returns one segment holding words already stable and new
        # ones; the stable words appear once.
        session = ProgressiveSession(ControlledWorker(), lambda event: None, overlap_ms=1000)
        a = Hypothesis(" one two three. Four five", (Segment(0, 2000, " one two three."),
                                                    Segment(2000, 3900, " Four five")))
        b = Hypothesis(" one two three. Four five six", (Segment(0, 2000, " one two three."),
                                                        Segment(2000, 4500, " Four five six")))
        session.stabilize(a, 4000)
        self.assertEqual(session.stabilize(b, 5000), " one two three. Four five six")
        self.assertEqual(session.stable_text, " one two three.")
        # The next decode starts 1000ms before the 2000ms boundary.
        c = Hypothesis(" three, four five six seven", (Segment(1000, 5200, " three, four five six seven"),))
        self.assertEqual(session.stabilize(c, 5400), " one two three. four five six seven")

    def test_join_overlap_keeps_text_that_does_not_repeat(self):
        self.assertEqual(join_overlap(" alpha beta", " gamma"), " alpha beta gamma")
        self.assertEqual(join_overlap(" alpha beta", " Beta, gamma"), " alpha beta gamma")
        self.assertEqual(join_overlap("", " gamma"), " gamma")
        self.assertEqual(join_overlap(" alpha", ""), " alpha")
        self.assertEqual(join_overlap(" alpha beta", " beta"), " alpha beta")

    def test_later_partial_uses_stable_boundary_overlap_and_returns_whole_span(self):
        worker = ScriptedWorker([
            Hypothesis("alpha beta", (Segment(0, 1000, "alpha"),
                                       Segment(1000, 2000, " beta"))),
            Hypothesis("alpha beta", (Segment(0, 1000, "alpha"),
                                       Segment(1000, 3500, " beta"))),
            # These timestamps are relative to the third call's PCM slice. Add the
            # 3000ms origin before merging the overlap and revised tail.
            Hypothesis(" beta gamma", (Segment(0, 500, " beta"),
                                        Segment(500, 2500, " gamma"))),
            Hypothesis("alpha beta gamma", ()),
        ])
        events = []
        session = ProgressiveSession(worker, events.append, partial_min_ms=2000,
                                     overlap_ms=500)
        session.start("slice", DecodeContext("", "", ()))
        session.append(0, b"\x01\x00" * 32000)
        self.assertTrue(worker.wait_calls(1))
        session.append(1, b"\x02\x00" * 32000)
        self.assertTrue(worker.wait_calls(2))
        session.append(2, b"\x03\x00" * 32000)
        self.assertTrue(worker.wait_calls(3))
        third_pcm, final = worker.calls[2]
        self.assertFalse(final)
        self.assertEqual(len(third_pcm), 3000 * 32)
        self.assertEqual(third_pcm[:2], b"\x02\x00",
                         "slice starts at stable 3500ms minus 500ms overlap")
        self.assertEqual(events[-1]["text"], "alpha beta gamma")
        session.finish(); self.assertTrue(session.done.wait(1))
        self.assertEqual(len(worker.calls[-1][0]), 6000 * 32,
                         "final inference always receives the whole clip")


class WorkerTest(unittest.TestCase):
    def test_cold_inference_after_long_service_idle_cannot_be_idle_unloaded(self):
        with mock.patch.object(logging.getLogger("tunel_asr"), "handle") as diagnostic:
            now = [0.0]
            sup = WorkerSupervisor(child_backend_factory, ("hang",), clock=lambda: now[0],
                                   idle_seconds=300, poll_interval=0.01)
            now[0] = 301
            cancel = threading.Event(); outcome = []
            thread = threading.Thread(target=lambda: outcome.append(self._call(sup, cancel)))
            thread.start()
            deadline = time.monotonic() + 1
            while not sup.is_alive and time.monotonic() < deadline: time.sleep(.005)
            self.assertTrue(sup.is_alive)
            self.assertFalse(sup.unload_if_idle(), "active cold inference must own the worker")
            self.assertTrue(sup.is_alive)
            cancel.set(); sup.abort(); thread.join(2)
        self.assertFalse(thread.is_alive())
        self.assertLessEqual(diagnostic.call_count, 1)
        for call in diagnostic.call_args_list:
            record = call.args[0]
            self.assertEqual(record.levelno, logging.WARNING)
            self.assertEqual(record.getMessage(), "dictation worker unavailable")


    def test_hung_worker_is_terminated_and_next_request_gets_fresh_worker(self):
        with mock.patch.object(logging.getLogger("tunel_asr"), "handle") as diagnostic:
            sup = WorkerSupervisor(child_backend_factory, ("hang",), poll_interval=0.01)
            cancel = threading.Event(); outcome = []
            thread = threading.Thread(target=lambda: outcome.append(self._call(sup, cancel)))
            thread.start(); time.sleep(0.05); cancel.set(); sup.abort(); thread.join(2)
            self.assertFalse(thread.is_alive()); self.assertFalse(sup.is_alive)
            sup.factory_args = ("ok",)
            result = sup.transcribe(memoryview(b"\0\0"), DecodeContext("", "", ()), True,
                                    threading.Event())
            self.assertEqual(result.text, "heard")
            sup.close()
        self.assertFalse(thread.is_alive())
        self.assertLessEqual(diagnostic.call_count, 1)
        for call in diagnostic.call_args_list:
            record = call.args[0]
            self.assertEqual(record.levelno, logging.WARNING)
            self.assertEqual(record.getMessage(), "dictation worker unavailable")


    @staticmethod
    def _call(sup, cancel):
        try:
            sup.transcribe(memoryview(b"\0\0"), DecodeContext("", "", ()), True, cancel)
        except WorkerCrashed:
            return "cancelled"
        return "unexpected"

    def test_idle_unload_reaps_worker(self):
        now = [0.0]
        sup = WorkerSupervisor(child_backend_factory, ("ok",), clock=lambda: now[0], idle_seconds=300)
        sup.transcribe(memoryview(b"\0\0"), DecodeContext("", "", ()), True, threading.Event())
        self.assertTrue(sup.is_alive)
        now[0] = 301
        self.assertTrue(sup.unload_if_idle())
        self.assertFalse(sup.is_alive)
        sup.transcribe(memoryview(b"\0\0"), DecodeContext("", "", ()), True,
                       threading.Event())
        self.assertTrue(sup.is_alive, "the next request lazily starts a fresh worker")
        sup.close()

    def test_default_keeps_the_warm_worker_loaded(self):
        now = [0.0]
        sup = WorkerSupervisor(child_backend_factory, ("ok",), clock=lambda: now[0])
        sup.transcribe(memoryview(b"\0\0"), DecodeContext("", "", ()), True,
                       threading.Event())
        now[0] = 24 * 60 * 60
        self.assertFalse(sup.unload_if_idle())
        self.assertTrue(sup.is_alive, "the default reintroduced a repeated cold start")
        sup.close()

    def test_running_inference_cannot_be_unloaded_after_clock_advance(self):
        with mock.patch.object(logging.getLogger("tunel_asr"), "handle") as diagnostic:
            now = [0.0]
            sup = WorkerSupervisor(child_backend_factory, ("hang",), clock=lambda: now[0],
                                   idle_seconds=300, poll_interval=0.01)
            cancel = threading.Event(); thread = threading.Thread(
                target=lambda: self._call(sup, cancel))
            thread.start()
            deadline = time.monotonic() + 1
            while not sup.is_alive and time.monotonic() < deadline: time.sleep(.005)
            now[0] = 1000
            self.assertFalse(sup.unload_if_idle())
            self.assertTrue(sup.is_alive)
            cancel.set(); sup.abort(); thread.join(2)
        self.assertFalse(thread.is_alive())
        self.assertLessEqual(diagnostic.call_count, 1)
        for call in diagnostic.call_args_list:
            record = call.args[0]
            self.assertEqual(record.levelno, logging.WARNING)
            self.assertEqual(record.getMessage(), "dictation worker unavailable")


    def test_worker_exception_is_fixed_and_private_text_is_not_logged(self):
        sup = WorkerSupervisor(child_backend_factory, ("crash",), poll_interval=0.01)
        with self.assertLogs("tunel_asr", logging.WARNING) as captured:
            with self.assertRaises(WorkerCrashed):
                sup.transcribe(memoryview(b"\0\0"), DecodeContext("private left", "", ()),
                               True, threading.Event())
        self.assertEqual(captured.output, ["WARNING:tunel_asr:dictation worker unavailable"])
        self.assertNotIn("private", " ".join(captured.output))
        self.assertNotIn("transcript", " ".join(captured.output))
        sup.close()

    def test_malformed_worker_reply_is_unavailable_and_worker_is_reaped(self):
        with self.assertLogs("tunel_asr", logging.WARNING) as captured:
            sup = WorkerSupervisor(child_backend_factory, ("malformed",), poll_interval=0.01)
            with self.assertRaises(WorkerCrashed):
                sup.transcribe(memoryview(b"\0\0"), DecodeContext("", "", ()),
                               True, threading.Event())
            self.assertFalse(sup.is_alive)
        self.assertEqual(captured.output, ["WARNING:tunel_asr:dictation worker unavailable"])



if __name__ == "__main__":
    unittest.main()
