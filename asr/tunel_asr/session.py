"""Bounded progressive transcription scheduler."""

from __future__ import annotations

import threading

from .backend import DecodeContext, Hypothesis, Segment
from .protocol import MAX_PCM_BYTES
from .worker import WorkerCrashed

PCM_BYTES_PER_MS = 32


class SessionError(ValueError):
    pass


def _word(token: str) -> str:
    return "".join(ch for ch in token.casefold() if ch.isalnum())


def join_overlap(stable: str, tail: str, max_words: int = 12) -> str:
    """`stable + tail`, without the words `tail` heard again.

    A later partial decodes from shortly before the stable boundary, so its
    first segment usually repeats the last words already stable. Whisper's
    segments span many words, so dropping whole segments behind the boundary
    does not remove them. Drop the longest run of leading tail words that
    equals the last stable words, compared without case or punctuation.
    """
    tail_words = tail.split()
    if not stable.strip() or not tail_words:
        return stable + tail
    stable_words = [_word(w) for w in stable.split()[-max_words:]]
    keys = [_word(w) for w in tail_words[:max_words]]
    for n in range(min(len(stable_words), len(keys)), 0, -1):
        if all(keys[:n]) and stable_words[-n:] == keys[:n]:
            rest = tail_words[n:]
            return stable + (" " + " ".join(rest) if rest else "")
    return stable + tail


class ProgressiveSession:
    def __init__(self, worker, emit, *, partial_min_ms=2_000, overlap_ms=1_000):
        self.worker = worker
        self.emit = emit
        self.partial_min_ms = partial_min_ms
        self.overlap_ms = overlap_ms
        self.done = threading.Event()
        self._cancel = threading.Event()
        self._condition = threading.Condition()
        self._audio = bytearray()
        self._next_seq = 0
        self._pending_watermark = 0
        self._last_partial_watermark = 0
        self._finish = False
        self._started = False
        self._revision = 0
        self._previous = None
        self._stable_boundary_ms = 0
        self.stable_text = ""
        self._terminal_lock = threading.Lock()
        self._terminal_emitted = False
        self.ingress_id = ""
        self.context = DecodeContext("", "", ())
        self._thread = None

    @property
    def retained_audio_bytes(self):
        with self._condition:
            return len(self._audio)

    def start(self, ingress_id: str, context: DecodeContext):
        if self._started or not ingress_id:
            raise SessionError("session start is invalid")
        self.ingress_id, self.context, self._started = ingress_id, context, True
        self._thread = threading.Thread(target=self._run, name="tunel-asr-session", daemon=True)
        self._thread.start()

    def append(self, chunk_seq: int, pcm: bytes):
        with self._condition:
            if not self._started or self._finish or self.done.is_set() or chunk_seq != self._next_seq:
                raise SessionError("append order is invalid")
            if not pcm or len(pcm) % 2 or len(self._audio) + len(pcm) > MAX_PCM_BYTES:
                raise SessionError("append PCM is invalid")
            self._audio.extend(pcm); self._next_seq += 1
            watermark = len(self._audio)
            if watermark // PCM_BYTES_PER_MS >= self.partial_min_ms and (
                watermark - self._last_partial_watermark >= self.partial_min_ms * PCM_BYTES_PER_MS
            ):
                self._pending_watermark = watermark
                self._condition.notify()

    def finish(self):
        with self._condition:
            if not self._started or self.done.is_set():
                raise SessionError("finish is invalid")
            self._finish = True
            self._pending_watermark = 0
            self._condition.notify()

    def cancel(self):
        self._cancel.set()
        self.worker.abort()
        with self._condition:
            self._audio.clear(); self._condition.notify_all()
        self.done.set()

    def stabilize(self, hypothesis: Hypothesis, watermark_ms: int) -> str:
        previous = self._previous
        boundary = max(0, watermark_ms - self.overlap_ms)
        if previous is not None and previous.segments and hypothesis.segments:
            alignment = None
            for old_index, old in enumerate(previous.segments):
                for new_index, new in enumerate(hypothesis.segments):
                    if (old.text == new.text
                            and abs(old.end_ms - new.end_ms) <= self.overlap_ms):
                        alignment = (old_index, new_index)
                        break
                if alignment is not None:
                    break
            if alignment is not None:
                old_index, new_index = alignment
                agreed = []
                while (old_index < len(previous.segments)
                       and new_index < len(hypothesis.segments)):
                    old = previous.segments[old_index]
                    new = hypothesis.segments[new_index]
                    if (old.text != new.text or old.end_ms > boundary
                            or new.end_ms > boundary):
                        break
                    agreed.append((old_index, new))
                    old_index += 1; new_index += 1
                if agreed:
                    newest_boundary = max(new.end_ms for _, new in agreed)
                    if not self.stable_text:
                        last_old = agreed[-1][0]
                        self.stable_text = "".join(
                            item.text for item in previous.segments[:last_old + 1]
                        )
                    elif newest_boundary > self._stable_boundary_ms:
                        self.stable_text = join_overlap(self.stable_text, "".join(
                            new.text for _, new in agreed
                            if new.end_ms > self._stable_boundary_ms
                        ))
                    self._stable_boundary_ms = max(
                        self._stable_boundary_ms, newest_boundary
                    )
        self._previous = hypothesis
        if not self.stable_text:
            return hypothesis.text
        return join_overlap(self.stable_text, "".join(
            segment.text for segment in hypothesis.segments
            if segment.end_ms > self._stable_boundary_ms
        ))

    def _run(self):
        try:
            while not self._cancel.is_set():
                with self._condition:
                    self._condition.wait_for(
                        lambda: self._cancel.is_set() or self._finish or self._pending_watermark
                    )
                    if self._cancel.is_set(): return
                    final = self._finish
                    watermark = len(self._audio) if final else self._pending_watermark
                    if not final:
                        self._pending_watermark = 0
                        self._last_partial_watermark = watermark
                    origin_ms = 0 if final else max(
                        0, self._stable_boundary_ms - self.overlap_ms
                    )
                    snapshot = bytes(
                        self._audio[origin_ms * PCM_BYTES_PER_MS:watermark]
                    )
                try:
                    result = self.worker.transcribe(memoryview(snapshot), self.context, final, self._cancel)
                except WorkerCrashed:
                    if not self._cancel.is_set():
                        self._emit_failed("final" if final else "partial", "unavailable")
                    return
                if self._cancel.is_set(): return
                self._revision += 1
                # Use the final whole-clip result without preserving the provisional
                # prefix. Prefix stabilization applies only to partial results.
                if final:
                    text = result.text
                else:
                    absolute = Hypothesis(result.text, tuple(
                        Segment(segment.start_ms + origin_ms,
                                segment.end_ms + origin_ms, segment.text)
                        for segment in result.segments
                    ))
                    text = self.stabilize(absolute, watermark // PCM_BYTES_PER_MS)
                if final:
                    if text.strip():
                        self._emit_terminal({"op": "final", "ingress_id": self.ingress_id,
                                             "revision": self._revision, "text": text})
                    else:
                        self._emit_failed("final", "no_speech")
                    return
                self.emit({"op": "partial", "ingress_id": self.ingress_id,
                           "revision": self._revision, "text": text,
                           "audio_through_ms": watermark // PCM_BYTES_PER_MS})
        finally:
            with self._condition:
                self._audio.clear()
            self.done.set()

    def _emit_failed(self, stage, reason):
        self._emit_terminal({"op": "failed", "ingress_id": self.ingress_id,
                             "stage": stage, "reason": reason})

    def fail(self, stage, reason):
        self._cancel.set()
        self.worker.abort()
        self._emit_failed(stage, reason)
        with self._condition:
            self._audio.clear(); self._condition.notify_all()
        self.done.set()

    def _emit_terminal(self, event):
        with self._terminal_lock:
            if self._terminal_emitted:
                return False
            self._terminal_emitted = True
        self.emit(event)
        return True
