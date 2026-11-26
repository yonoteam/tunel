"""One reusable, supervised inference child process."""

from __future__ import annotations

import logging
import multiprocessing
import threading
import time

from .backend import DecodeContext, Hypothesis, Segment

LOG = logging.getLogger("tunel_asr")
MAX_REPLY_TEXT_BYTES = 65_536
MAX_REPLY_SEGMENTS = 4_096


class WorkerCrashed(RuntimeError):
    pass


def _child(connection, factory, factory_args):
    try:
        backend = factory(*factory_args)
        while True:
            command = connection.recv()
            if command is None:
                return
            pcm, context, final = command
            try:
                result = backend.transcribe(memoryview(pcm), context, final)
                connection.send(("ok", result) if _valid_hypothesis(result)
                                else ("failed", None))
            except BaseException:
                connection.send(("failed", None))
    except (EOFError, BrokenPipeError):
        return
    finally:
        connection.close()


class WorkerSupervisor:
    def __init__(self, factory, factory_args=(), *, poll_interval=0.05,
                 idle_seconds=None, clock=time.monotonic):
        self.factory = factory
        self.factory_args = factory_args
        self.poll_interval = poll_interval
        self.idle_seconds = idle_seconds
        self.clock = clock
        self._process = None
        self._connection = None
        self._lock = threading.Lock()
        self._state_lock = threading.RLock()
        self._last_used = clock()

    @property
    def is_alive(self):
        with self._state_lock:
            return self._process is not None and self._process.is_alive()

    def _start(self):
        with self._state_lock:
            if self._process is not None and self._process.is_alive():
                return
            old_process, old_connection = self._process, self._connection
            self._process = self._connection = None
            _dispose(old_process, old_connection, terminate=False)
            parent, child = multiprocessing.get_context("spawn").Pipe(duplex=True)
            process = multiprocessing.get_context("spawn").Process(
                target=_child, args=(child, self.factory, self.factory_args), daemon=True
            )
            process.start(); child.close()
            self._process, self._connection = process, parent
            self._last_used = self.clock()

    def transcribe(self, pcm: memoryview, context: DecodeContext, final: bool,
                   cancel: threading.Event) -> Hypothesis:
        with self._lock:
            self._start()
            # Start the idle interval when inference acquires the child. Time since
            # supervisor construction must not cause a cold inference to be unloaded.
            self._last_used = self.clock()
            connection = self._connection
            try:
                connection.send((bytes(pcm), context, final))
                while not connection.poll(self.poll_interval):
                    if cancel.is_set() or not self.is_alive:
                        self._terminate()
                        raise WorkerCrashed("worker unavailable")
                status, result = connection.recv()
                if status != "ok" or not _valid_hypothesis(result):
                    LOG.warning("dictation worker unavailable")
                    self._terminate()
                    raise WorkerCrashed("worker unavailable")
                self._last_used = self.clock()
                return result
            except (EOFError, BrokenPipeError, OSError):
                LOG.warning("dictation worker unavailable")
                self._terminate()
                raise WorkerCrashed("worker unavailable") from None

    def abort(self):
        self._terminate()

    def unload_if_idle(self):
        # Do not block on or unload an active inference. Its completion refreshes
        # `_last_used` before a subsequent idle check can unload the child.
        if not self._lock.acquire(blocking=False):
            return False
        try:
            if (self.idle_seconds is not None and self.is_alive
                    and self.clock() - self._last_used >= self.idle_seconds):
                self._terminate(); return True
            return False
        finally:
            self._lock.release()

    def _terminate(self):
        with self._state_lock:
            process, connection = self._process, self._connection
            self._process = self._connection = None
        _dispose(process, connection, terminate=True)

    def close(self):
        with self._lock:
            with self._state_lock:
                process, connection = self._process, self._connection
                self._process = self._connection = None
            if process is not None and process.is_alive():
                try:
                    connection.send(None)
                except (OSError, BrokenPipeError):
                    pass
            _dispose(process, connection, terminate=False)


def _dispose(process, connection, *, terminate):
    if connection is not None:
        connection.close()
    if process is not None:
        if terminate and process.is_alive():
            process.terminate()
        process.join(timeout=1)
        if process.is_alive():
            process.kill(); process.join(timeout=1)


def _valid_hypothesis(value):
    try:
        if not isinstance(value, Hypothesis) or len(value.text.encode()) > MAX_REPLY_TEXT_BYTES:
            return False
        if len(value.segments) > MAX_REPLY_SEGMENTS:
            return False
        if sum(len(segment.text.encode()) for segment in value.segments
               if isinstance(segment, Segment)) > MAX_REPLY_TEXT_BYTES:
            return False
        return all(isinstance(segment, Segment) and segment.start_ms >= 0
                   and segment.end_ms >= segment.start_ms
                   for segment in value.segments)
    except (AttributeError, UnicodeEncodeError):
        return False
