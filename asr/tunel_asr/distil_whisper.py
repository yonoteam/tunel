"""Pinned faster-whisper adapter.  Heavy imports are intentionally lazy."""

from __future__ import annotations

import hashlib
import threading
from importlib import import_module
from pathlib import Path

from .backend import BackendCapabilities, DecodeContext, Hypothesis, Segment

CONTEXT_MAX_BYTES = 4_096
VOCABULARY_MAX_BYTES = 8_192
VOCABULARY_MAX_TERMS = 128
VOCABULARY_TERM_MAX_BYTES = 128
MODEL_REPOSITORY = "distil-whisper/distil-large-v3.5-ct2"
MODEL_REVISION = "9793ccc07920e0f830e1dba0343efcdf0ef8c903"


class ModelVerificationError(ValueError):
    pass


def verify_model(model_path: Path, lock: dict) -> None:
    model_path = Path(model_path)
    if model_path.is_symlink() or not model_path.is_dir():
        raise ModelVerificationError("model directory is not regular")
    expected = lock.get("files")
    if (lock.get("repository") != MODEL_REPOSITORY
            or lock.get("revision") != MODEL_REVISION
            or not isinstance(expected, dict) or not expected):
        raise ModelVerificationError("model lock is invalid")
    try:
        actual = {entry.name for entry in model_path.iterdir()}
    except OSError:
        raise ModelVerificationError("model directory is unavailable") from None
    if actual != set(expected):
        raise ModelVerificationError("model file set does not match lock")
    for name, digest in expected.items():
        path = model_path / name
        if path.is_symlink() or not path.is_file():
            raise ModelVerificationError("model file is not regular")
        hasher = hashlib.sha256()
        with path.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                hasher.update(chunk)
        if hasher.hexdigest() != digest:
            raise ModelVerificationError("model digest does not match lock")


def _bounded_utf8(value: str, ceiling: int) -> str:
    return value.encode()[:ceiling].decode("utf-8", "ignore")


class DistilWhisperBackend:
    def __init__(self, model_path, model_lock):
        model_path = Path(model_path)
        verify_model(model_path, model_lock)
        # faster-whisper constructs a disabled tqdm bar for every decode. Its
        # default lock is a multiprocessing.RLock, whose named semaphore
        # survives until the service exits when a wedged inference child has
        # to be terminated. This worker is single-process and serialised by
        # WorkerSupervisor, so a thread lock provides the needed coordination
        # without creating a child-owned multiprocessing resource.
        import_module("tqdm").tqdm.set_lock(threading.RLock())
        faster_whisper = import_module("faster_whisper")
        self._numpy = import_module("numpy")
        self._model = faster_whisper.WhisperModel(
            str(model_path), device="cuda", compute_type="int8_float16", num_workers=1
        )

    def capabilities(self):
        return BackendCapabilities("en", True, True, True)

    def transcribe(self, pcm: memoryview, context: DecodeContext, final: bool):
        # ``frombuffer`` is the zero-copy PCM view.  ``astype`` is the one owned
        # float32 inference snapshot, so later appends cannot mutate it.
        samples = self._numpy.frombuffer(pcm, dtype="<i2").astype(self._numpy.float32, copy=True)
        samples /= 32768.0
        prompt = _bounded_utf8(context.left_context, CONTEXT_MAX_BYTES)
        terms = []
        used = 0
        for term in context.vocabulary[:VOCABULARY_MAX_TERMS]:
            clean = _bounded_utf8(term, VOCABULARY_TERM_MAX_BYTES)
            extra = len(clean.encode()) + (1 if terms else 0)
            if used + extra > VOCABULARY_MAX_BYTES: break
            terms.append(clean); used += extra
        segments, _ = self._model.transcribe(
            samples, language="en", beam_size=5 if final else 1,
            initial_prompt=prompt, hotwords=" ".join(terms),
        )
        values = tuple(Segment(round(item.start * 1000), round(item.end * 1000), item.text)
                       for item in segments)
        return Hypothesis("".join(item.text for item in values), values)
