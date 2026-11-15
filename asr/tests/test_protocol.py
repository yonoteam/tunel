import io
import json
import struct
import unittest

from tunel_asr.protocol import (
    MAX_BODY_BYTES,
    ProtocolError,
    read_packet,
    write_packet,
)


class Fragmented(io.BytesIO):
    def read(self, size=-1):
        return super().read(min(size, 3) if size >= 0 else 3)


class ProtocolTest(unittest.TestCase):
    def test_absolute_deadline_spans_prefix_header_and_body(self):
        wire = io.BytesIO()
        write_packet(wire, {"op": "append", "ingress_id": "i", "chunk_seq": 0}, b"\0\0")
        now = [0.0]
        timeouts = []

        class ClockedDrip(io.BytesIO):
            def read(self, size=-1):
                now[0] += 0.02
                return super().read(size)

        with self.assertRaises(ProtocolError):
            read_packet(ClockedDrip(wire.getvalue()), validate="command",
                        deadline=0.05, clock=lambda: now[0],
                        set_read_timeout=timeouts.append)
        self.assertGreaterEqual(now[0], 0.05)
        self.assertTrue(all(0 < timeout <= 0.05 for timeout in timeouts))
        self.assertEqual(timeouts, sorted(timeouts, reverse=True))

    def test_fragmented_packet_round_trip_matches_rust_framing(self):
        header = {"op": "append", "ingress_id": "server-1", "chunk_seq": 4}
        wire = io.BytesIO()
        write_packet(wire, header, b"\x00\x80\xff\x7f")
        encoded = wire.getvalue()
        length = struct.unpack(">I", encoded[:4])[0]
        envelope = json.loads(encoded[4 : 4 + length])
        self.assertEqual(envelope, {"header": header, "body_len": 4})
        self.assertEqual(read_packet(Fragmented(encoded)), (header, b"\x00\x80\xff\x7f"))

    def test_rejects_unknown_operation_fields_and_oversized_body_before_read(self):
        for header in (
            {"op": "mystery", "ingress_id": "i"},
            {"op": "finish", "ingress_id": "i", "extra": "secret"},
        ):
            wire = io.BytesIO()
            write_packet(wire, header, b"")
            with self.assertRaises(ProtocolError):
                read_packet(io.BytesIO(wire.getvalue()), validate="command")

        envelope = json.dumps(
            {"header": {"op": "append", "ingress_id": "i", "chunk_seq": 0},
             "body_len": MAX_BODY_BYTES + 1}, separators=(",", ":")
        ).encode()
        with self.assertRaises(ProtocolError):
            read_packet(io.BytesIO(struct.pack(">I", len(envelope)) + envelope))

    def test_strict_command_and_event_words(self):
        cases = [
            ({"op": "start", "ingress_id": "i", "audio_format": "pcm_s16le_16khz_mono",
              "language": "en", "left_context": "", "right_context": "", "vocabulary": []}, b""),
            ({"op": "append", "ingress_id": "i", "chunk_seq": 0}, b"\x00\x00"),
            ({"op": "finish", "ingress_id": "i"}, b""),
            ({"op": "cancel", "ingress_id": "i"}, b""),
        ]
        for header, body in cases:
            wire = io.BytesIO(); write_packet(wire, header, body)
            self.assertEqual(read_packet(io.BytesIO(wire.getvalue()), validate="command"), (header, body))

        with self.assertRaises(ProtocolError):
            wire = io.BytesIO(); write_packet(wire, cases[1][0], b"x")
            read_packet(io.BytesIO(wire.getvalue()), validate="command")

    def test_rust_integer_widths_reject_bool_negative_and_overflow(self):
        for seq in (0, 2**32 - 1):
            header = {"op": "append", "ingress_id": "i", "chunk_seq": seq}
            wire = io.BytesIO(); write_packet(wire, header, b"\0\0")
            self.assertEqual(read_packet(io.BytesIO(wire.getvalue()), validate="command")[0], header)
        for seq in (True, False, -1, 2**32):
            wire = io.BytesIO(); write_packet(
                wire, {"op": "append", "ingress_id": "i", "chunk_seq": seq}, b"\0\0")
            with self.assertRaises(ProtocolError):
                read_packet(io.BytesIO(wire.getvalue()), validate="command")
        for field in ("revision", "audio_through_ms"):
            for invalid in (True, False, -1, 2**64):
                event = {"op": "partial", "ingress_id": "i", "revision": 1,
                         "text": "", "audio_through_ms": 0}
                event[field] = invalid
                wire = io.BytesIO(); write_packet(wire, event)
                with self.assertRaises(ProtocolError):
                    read_packet(io.BytesIO(wire.getvalue()), validate="event")
        event = {"op": "partial", "ingress_id": "i", "revision": 2**64 - 1,
                 "text": "", "audio_through_ms": 2**64 - 1}
        wire = io.BytesIO(); write_packet(wire, event)
        self.assertEqual(read_packet(io.BytesIO(wire.getvalue()), validate="event")[0], event)


if __name__ == "__main__":
    unittest.main()
