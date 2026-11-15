"""Strict Python peer of ``proto::dictation``'s bounded packet codec."""

from __future__ import annotations

import json
import struct
import time
from collections.abc import Callable
from typing import BinaryIO, Literal

MAX_HEADER_BYTES = 49_152
MAX_BODY_BYTES = 65_536
MAX_PCM_BYTES = 16_000 * 2 * 120
MAX_CONTEXT_BYTES = 4_096
MAX_VOCABULARY_TERMS = 128
MAX_VOCABULARY_TERM_BYTES = 128
MAX_VOCABULARY_BYTES = 8_192
U32_MAX = 2**32 - 1
U64_MAX = 2**64 - 1

FAILURE_STAGES = {"admission", "upload", "partial", "final"}
FAILURE_REASONS = {
    "busy", "unavailable", "expired", "refused", "too_large", "timeout",
    "no_speech", "interrupted",
}


class ProtocolError(ValueError):
    """A fixed-word protocol violation; it never contains received content."""


def _exact(mapping: object, fields: set[str]) -> dict:
    if not isinstance(mapping, dict) or set(mapping) != fields:
        raise ProtocolError("packet fields are invalid")
    return mapping


def validate_command(header: object, body: bytes) -> dict:
    if not isinstance(header, dict) or not isinstance(header.get("op"), str):
        raise ProtocolError("command is malformed")
    op = header["op"]
    if op == "start":
        value = _exact(header, {"op", "ingress_id", "audio_format", "language",
                                "left_context", "right_context", "vocabulary"})
        if body:
            raise ProtocolError("start body is invalid")
        if value["audio_format"] != "pcm_s16le_16khz_mono" or value["language"] != "en":
            raise ProtocolError("start format is invalid")
        for name in ("ingress_id", "left_context", "right_context"):
            if not isinstance(value[name], str) or (name == "ingress_id" and not value[name]):
                raise ProtocolError("start text is invalid")
        if any(len(value[name].encode()) > MAX_CONTEXT_BYTES for name in ("left_context", "right_context")):
            raise ProtocolError("start context is too large")
        vocabulary = value["vocabulary"]
        if not isinstance(vocabulary, list) or len(vocabulary) > MAX_VOCABULARY_TERMS:
            raise ProtocolError("start vocabulary is invalid")
        if any(not isinstance(term, str) or not term or len(term.encode()) > MAX_VOCABULARY_TERM_BYTES
               for term in vocabulary) or sum(len(term.encode()) for term in vocabulary) > MAX_VOCABULARY_BYTES:
            raise ProtocolError("start vocabulary is invalid")
    elif op == "append":
        value = _exact(header, {"op", "ingress_id", "chunk_seq"})
        if not body or len(body) % 2:
            raise ProtocolError("append PCM is invalid")
        if (not isinstance(value["chunk_seq"], int)
                or isinstance(value["chunk_seq"], bool)
                or not 0 <= value["chunk_seq"] <= U32_MAX):
            raise ProtocolError("append sequence is invalid")
    elif op in {"finish", "cancel"}:
        value = _exact(header, {"op", "ingress_id"})
        if body:
            raise ProtocolError("terminal body is invalid")
    else:
        raise ProtocolError("command operation is invalid")
    if not isinstance(value["ingress_id"], str) or not value["ingress_id"]:
        raise ProtocolError("ingress id is invalid")
    return value


def validate_event(header: object, body: bytes) -> dict:
    if body or not isinstance(header, dict) or not isinstance(header.get("op"), str):
        raise ProtocolError("event is malformed")
    op = header["op"]
    if op == "partial":
        value = _exact(header, {"op", "ingress_id", "revision", "text", "audio_through_ms"})
        if (not isinstance(value["audio_through_ms"], int)
                or isinstance(value["audio_through_ms"], bool)
                or not 0 <= value["audio_through_ms"] <= U64_MAX):
            raise ProtocolError("partial watermark is invalid")
    elif op == "final":
        value = _exact(header, {"op", "ingress_id", "revision", "text"})
    elif op == "failed":
        value = _exact(header, {"op", "ingress_id", "stage", "reason"})
        if value["stage"] not in FAILURE_STAGES or value["reason"] not in FAILURE_REASONS:
            raise ProtocolError("failure word is invalid")
    else:
        raise ProtocolError("event operation is invalid")
    if not isinstance(value["ingress_id"], str) or not value["ingress_id"]:
        raise ProtocolError("ingress id is invalid")
    if op in {"partial", "final"}:
        if (not isinstance(value["revision"], int)
                or isinstance(value["revision"], bool)
                or not 1 <= value["revision"] <= U64_MAX):
            raise ProtocolError("revision is invalid")
        if not isinstance(value["text"], str):
            raise ProtocolError("event text is invalid")
    return value


def _remaining(deadline: float | None, clock: Callable[[], float]) -> float | None:
    if deadline is None:
        return None
    remaining = deadline - clock()
    if remaining <= 0:
        raise ProtocolError("packet deadline expired")
    return remaining


def _read_exact(reader: BinaryIO, count: int, *, deadline: float | None,
                clock: Callable[[], float],
                set_read_timeout: Callable[[float], None] | None) -> bytes:
    chunks = bytearray()
    while len(chunks) < count:
        remaining = _remaining(deadline, clock)
        if remaining is not None and set_read_timeout is not None:
            set_read_timeout(remaining)
        try:
            piece = reader.read(count - len(chunks))
        except TimeoutError:
            raise ProtocolError("packet deadline expired") from None
        if deadline is not None and clock() >= deadline:
            raise ProtocolError("packet deadline expired")
        if not piece:
            raise EOFError("packet is truncated")
        chunks.extend(piece)
    return bytes(chunks)


def read_packet(reader: BinaryIO, *, validate: Literal["command", "event"] | None = None,
                deadline: float | None = None,
                clock: Callable[[], float] = time.monotonic,
                set_read_timeout: Callable[[float], None] | None = None):
    prefix = _read_exact(reader, 4, deadline=deadline, clock=clock,
                         set_read_timeout=set_read_timeout)
    header_len = struct.unpack(">I", prefix)[0]
    if not 0 < header_len <= MAX_HEADER_BYTES:
        raise ProtocolError("packet header length is invalid")
    raw = _read_exact(reader, header_len, deadline=deadline, clock=clock,
                      set_read_timeout=set_read_timeout)
    try:
        envelope = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise ProtocolError("packet header is malformed") from None
    envelope = _exact(envelope, {"header", "body_len"})
    body_len = envelope["body_len"]
    if not isinstance(body_len, int) or isinstance(body_len, bool) or not 0 <= body_len <= MAX_BODY_BYTES:
        raise ProtocolError("packet body length is invalid")
    body = _read_exact(reader, body_len, deadline=deadline, clock=clock,
                       set_read_timeout=set_read_timeout)
    header = envelope["header"]
    if validate == "command":
        header = validate_command(header, body)
    elif validate == "event":
        header = validate_event(header, body)
    return header, body


def write_packet(writer: BinaryIO, header: dict, body: bytes = b"") -> None:
    if len(body) > MAX_BODY_BYTES:
        raise ProtocolError("packet body is too large")
    encoded = json.dumps({"header": header, "body_len": len(body)},
                         separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    if not encoded or len(encoded) > MAX_HEADER_BYTES:
        raise ProtocolError("packet header is too large")
    writer.write(struct.pack(">I", len(encoded)))
    writer.write(encoded)
    writer.write(body)
    if hasattr(writer, "flush"):
        writer.flush()
