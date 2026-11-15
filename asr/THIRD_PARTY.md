# Local dictation third-party software

The first backend uses the `distil-whisper/distil-large-v3.5-ct2` model at
revision `9793ccc07920e0f830e1dba0343efcdf0ef8c903`. Its repository metadata
identifies the model as MIT licensed. `model.lock.json` limits the installed
snapshot to the five files needed by CTranslate2 and pins their SHA-256 values.

The Python versions and license identifiers below were read from the installed
package metadata used by the 2026-10-21 A500 probe. The lock file is the source
of truth for exact versions.

| Packages | Package metadata license |
| --- | --- |
| faster-whisper, CTranslate2, anyio, filelock, h11, ONNX Runtime, truststore | MIT |
| PyAV, click, fsspec, httpcore2, httpx2, idna | BSD-3-Clause |
| huggingface_hub, hf-xet | Apache-2.0 |
| tokenizers | Apache Software License (classifier) |
| flatbuffers | Apache 2.0 |
| packaging | Apache-2.0 OR BSD-2-Clause |
| protobuf | 3-Clause BSD |
| PyYAML | MIT |
| NumPy | BSD-3-Clause AND 0BSD AND MIT AND Zlib AND CC0-1.0 |
| tqdm | MPL-2.0 AND MIT |
| typing_extensions | PSF-2.0 |
| nvidia-cublas-cu12, nvidia-cuda-nvrtc-cu12, nvidia-cudnn-cu12 | NVIDIA proprietary package license |

PyAV remains installed because it is a declared faster-whisper dependency.
The production adapter gives faster-whisper an in-memory NumPy array and never
uses the PyAV file decoder.
