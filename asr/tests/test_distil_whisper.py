import hashlib
import json
import tempfile
import types
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from tunel_asr.backend import DecodeContext
from tunel_asr.distil_whisper import DistilWhisperBackend, ModelVerificationError, verify_model


class FakeArray:
    def __init__(self, values=b""):
        self.values = values
        self.dtype = "float32"
    def astype(self, dtype, copy=True):
        self.dtype = dtype; return self
    def __itruediv__(self, number):
        return self


class FakeNumpy(types.SimpleNamespace):
    float32 = "float32"
    def frombuffer(self, pcm, dtype):
        self.seen = (pcm, dtype)
        return FakeArray(bytes(pcm))


class FakeTokenizer:
    """One token per whitespace-separated word."""
    def encode(self, text, add_special_tokens=True):
        assert add_special_tokens is False
        return types.SimpleNamespace(ids=text.split())


class FakeModel:
    init = None
    call = None
    hf_tokenizer = FakeTokenizer()
    def __init__(self, *args, **kwargs):
        type(self).init = (args, kwargs)
    def transcribe(self, audio, **kwargs):
        type(self).call = (audio, kwargs)
        return iter([types.SimpleNamespace(start=0.0, end=1.25, text=" words")]), object()


class DistilTest(unittest.TestCase):
    def modules(self, numpy):
        self.progress = Mock()
        return {
            "numpy": numpy,
            "tqdm": types.SimpleNamespace(tqdm=self.progress),
            "faster_whisper": types.SimpleNamespace(
                WhisperModel=FakeModel,
            ),
        }

    def model_dir(self):
        temp = tempfile.TemporaryDirectory(); root = Path(temp.name)
        files = {}
        for name in ("config.json", "model.bin", "preprocessor_config.json", "tokenizer.json", "vocabulary.json"):
            (root / name).write_bytes(name.encode()); files[name] = hashlib.sha256(name.encode()).hexdigest()
        lock = {"repository": "distil-whisper/distil-large-v3.5-ct2", "revision": "9793ccc07920e0f830e1dba0343efcdf0ef8c903", "files": files}
        return temp, root, lock

    def test_exact_adapter_contract_uses_numpy_not_decoder_path(self):
        temp, root, lock = self.model_dir(); np = FakeNumpy()
        decoder = Mock(side_effect=AssertionError("PyAV decoder path was used"))
        modules = self.modules(np)
        modules["faster_whisper"].audio = types.SimpleNamespace(decode_audio=decoder)
        with patch("tunel_asr.distil_whisper.import_module", side_effect=modules.__getitem__):
            backend = DistilWhisperBackend(root, lock)
            result = backend.transcribe(memoryview(b"\0\0" * 16),
                DecodeContext("left words", "right ignored", ("math", "src/lib")), final=False)
        self.assertEqual(FakeModel.init, ((str(root),), {"device": "cuda", "compute_type": "int8_float16", "num_workers": 1}))
        audio, kwargs = FakeModel.call
        self.assertIsInstance(audio, FakeArray)
        # The text around the caret is never passed as a prompt.
        self.assertEqual(kwargs, {"language": "en", "beam_size": 1, "hotwords": "math src/lib"})
        self.assertEqual(result.text, " words")
        self.assertEqual(result.segments[0].end_ms, 1250)
        decoder.assert_not_called()
        temp.cleanup()

    def test_adapter_replaces_tqdm_multiprocessing_lock_before_model_load(self):
        temp, root, lock = self.model_dir(); np = FakeNumpy()
        modules = self.modules(np)

        def model_after_lock(*args, **kwargs):
            self.assertTrue(self.progress.set_lock.called)
            return FakeModel(*args, **kwargs)

        modules["faster_whisper"].WhisperModel = model_after_lock
        with patch("tunel_asr.distil_whisper.import_module", side_effect=modules.__getitem__):
            DistilWhisperBackend(root, lock)

        progress_lock = self.progress.set_lock.call_args.args[0]
        self.assertTrue(progress_lock.acquire(blocking=False))
        progress_lock.release()
        temp.cleanup()

    def test_final_beam_and_bounded_context(self):
        temp, root, lock = self.model_dir(); np = FakeNumpy()
        modules = self.modules(np)
        with patch("tunel_asr.distil_whisper.import_module", side_effect=modules.__getitem__):
            backend = DistilWhisperBackend(root, lock)
            backend.transcribe(memoryview(b"\0\0"), DecodeContext("x" * 5000, "suffix", ("y" * 200,)), True)
        self.assertEqual(FakeModel.call[1]["beam_size"], 5)
        self.assertNotIn("initial_prompt", FakeModel.call[1])
        self.assertLessEqual(len(FakeModel.call[1]["hotwords"].encode()), 8192)
        temp.cleanup()

    def test_vocabulary_stays_within_a_quarter_of_the_decoder_window(self):
        # The largest vocabulary the protocol admits: whole terms are kept in
        # order until the next one would pass the budget, so speech keeps
        # three quarters of Whisper's window.
        temp, root, lock = self.model_dir(); np = FakeNumpy()
        modules = self.modules(np)
        vocabulary = tuple(f"term{i} two" for i in range(128))
        with patch("tunel_asr.distil_whisper.import_module", side_effect=modules.__getitem__):
            backend = DistilWhisperBackend(root, lock)
            backend.transcribe(memoryview(b"\0\0"), DecodeContext("left " * 800, "", vocabulary), False)
        hotwords = FakeModel.call[1]["hotwords"]
        self.assertEqual(len(hotwords.split()), 112)
        self.assertEqual(hotwords, " ".join(vocabulary[:56]))
        temp.cleanup()

    def test_no_vocabulary_sends_no_hotwords(self):
        temp, root, lock = self.model_dir(); np = FakeNumpy()
        modules = self.modules(np)
        with patch("tunel_asr.distil_whisper.import_module", side_effect=modules.__getitem__):
            backend = DistilWhisperBackend(root, lock)
            backend.transcribe(memoryview(b"\0\0"), DecodeContext("left", "", ()), False)
        self.assertIsNone(FakeModel.call[1]["hotwords"])
        temp.cleanup()

    def test_verification_rejects_extra_missing_symlink_and_hash_before_constructor(self):
        temp, root, lock = self.model_dir()
        verify_model(root, lock)
        wrong_revision = dict(lock, revision="moving-target")
        with self.assertRaises(ModelVerificationError): verify_model(root, wrong_revision)
        (root / "extra").write_text("x")
        with self.assertRaises(ModelVerificationError): verify_model(root, lock)
        (root / "extra").unlink(); (root / "model.bin").write_text("wrong")
        with self.assertRaises(ModelVerificationError): verify_model(root, lock)
        (root / "model.bin").unlink(); (root / "model.bin").symlink_to(root / "config.json")
        with self.assertRaises(ModelVerificationError): verify_model(root, lock)
        temp.cleanup()


if __name__ == "__main__":
    unittest.main()
