"""Model-neutral ASR types.  No model or GPU dependency belongs here."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol


@dataclass(frozen=True)
class BackendCapabilities:
    language: str
    progressive: bool
    initial_context: bool
    vocabulary_hints: bool


@dataclass(frozen=True)
class DecodeContext:
    left_context: str
    right_context: str
    vocabulary: tuple[str, ...]


@dataclass(frozen=True)
class Segment:
    start_ms: int
    end_ms: int
    text: str


@dataclass(frozen=True)
class Hypothesis:
    text: str
    segments: tuple[Segment, ...]


class AsrBackend(Protocol):
    def capabilities(self) -> BackendCapabilities: ...

    def transcribe(
        self, pcm: memoryview, context: DecodeContext, final: bool
    ) -> Hypothesis: ...
