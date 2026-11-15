"""AF_UNIX service for one bounded local dictation job."""

from __future__ import annotations

import argparse
import errno
import json
import logging
import os
import select
import signal
import socket
import stat
import sys
import threading
import time
from pathlib import Path

from .backend import DecodeContext
from .distil_whisper import DistilWhisperBackend, verify_model
from .protocol import MAX_PCM_BYTES, ProtocolError, read_packet, write_packet
from .session import ProgressiveSession, SessionError
from .worker import WorkerSupervisor

LOG = logging.getLogger("tunel_asr")


class SocketPathError(RuntimeError):
    pass


def _make_backend(model_path: str, model_lock: dict):
    return DistilWhisperBackend(model_path, model_lock)


class AsrService:
    def __init__(self, socket_path, worker, *, final_timeout=30.0,
                 prestart_limit=4, start_timeout=5.0):
        self.socket_path = Path(socket_path)
        self.worker = worker
        self.final_timeout = final_timeout
        self.start_timeout = start_timeout
        self.prestart_limit = prestart_limit
        self._listener = None
        self.ready = threading.Event()
        self._bound_identity = None
        self._socket_cleanup_lock = threading.RLock()
        self._stopping = threading.Event()
        self._active_lock = threading.Lock()
        self._active_session = None
        self._clients = set()
        self._clients_lock = threading.Lock()
        self._threads = set()
        self._prestart_slots = threading.BoundedSemaphore(prestart_limit)

    @property
    def active(self):
        with self._active_lock:
            return self._active_session is not None

    @property
    def handler_count(self):
        with self._clients_lock:
            return len(self._threads)

    def bind(self):
        if not self.socket_path.parent.is_dir():
            raise SocketPathError("ASR socket parent does not exist")
        try:
            existing = self.socket_path.lstat()
        except FileNotFoundError:
            existing = None
        if existing is not None:
            if existing.st_uid != os.getuid() or not stat.S_ISSOCK(existing.st_mode):
                raise SocketPathError("ASR socket path is not an owned socket")
            probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                probe.connect(str(self.socket_path))
            except OSError as error:
                if error.errno not in {errno.ECONNREFUSED, errno.ENOENT}:
                    raise SocketPathError("ASR socket cannot be checked safely") from None
            else:
                raise SocketPathError("ASR socket is already active")
            finally:
                probe.close()
            current = self.socket_path.lstat()
            if (current.st_dev, current.st_ino) != (existing.st_dev, existing.st_ino):
                raise SocketPathError("ASR socket changed while checking it")
            self.socket_path.unlink()
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old_umask = os.umask(0o077)
        try:
            listener.bind(str(self.socket_path))
        finally:
            os.umask(old_umask)
        os.chmod(self.socket_path, 0o600)
        listener.listen(self.prestart_limit); listener.settimeout(0.25)
        identity = self.socket_path.lstat()
        with self._socket_cleanup_lock:
            self._bound_identity = (identity.st_dev, identity.st_ino)
        self._listener = listener
        self.ready.set()

    def serve(self):
        if self._listener is None: self.bind()
        try:
            while not self._stopping.is_set():
                try:
                    client, _ = self._listener.accept()
                except socket.timeout:
                    self.worker.unload_if_idle()
                    continue
                except OSError:
                    if self._stopping.is_set(): break
                    raise
                if not self._prestart_slots.acquire(blocking=False):
                    client.close()
                    continue
                thread = threading.Thread(target=self._handle, args=(client,), daemon=True)
                try:
                    with self._clients_lock:
                        self._clients.add(client); self._threads.add(thread); thread.start()
                except BaseException:
                    with self._clients_lock:
                        self._clients.discard(client); self._threads.discard(thread)
                    self._prestart_slots.release(); client.close()
                    raise
        finally:
            self._cleanup_socket()

    def _handle(self, client):
        stream = None
        session = None
        ingress_id = None
        write_lock = threading.Lock()

        def emit(event):
            try:
                with write_lock:
                    if stream is None: raise OSError("client stream unavailable")
                    write_packet(stream, event)
            except (OSError, ValueError):
                if session is not None: session.cancel()

        try:
            start_deadline = time.monotonic() + self.start_timeout
            stream = client.makefile("rwb", buffering=0)
            header, body = read_packet(
                stream, validate="command", deadline=start_deadline,
                set_read_timeout=client.settimeout,
            )
            if header["op"] != "start":
                raise ProtocolError("first command is not start")
            client.settimeout(None)
            ingress_id = header["ingress_id"]
            with self._active_lock:
                if self._active_session is not None:
                    emit({"op": "failed", "ingress_id": ingress_id,
                          "stage": "admission", "reason": "busy"})
                    return
                context = DecodeContext(header["left_context"], header["right_context"],
                                        tuple(header["vocabulary"]))
                session = ProgressiveSession(self.worker, emit)
                self._active_session = session
            session.start(ingress_id, context)
            while not self._stopping.is_set():
                header, body = read_packet(stream, validate="command")
                if header["ingress_id"] != ingress_id:
                    raise ProtocolError("ingress id changed")
                if header["op"] == "append":
                    if session.retained_audio_bytes + len(body) > MAX_PCM_BYTES:
                        emit({"op": "failed", "ingress_id": ingress_id,
                              "stage": "upload", "reason": "too_large"})
                        return
                    session.append(header["chunk_seq"], body)
                elif header["op"] == "finish":
                    final_deadline = time.monotonic() + self.final_timeout
                    session.finish()
                    final_state = self._wait_final(
                        client, stream, session, ingress_id, final_deadline
                    )
                    if final_state == "timeout":
                        session.fail("final", "timeout")
                    elif final_state != "done":
                        session.cancel()
                    return
                elif header["op"] == "cancel":
                    session.cancel(); return
                else:
                    raise ProtocolError("unexpected command")
        except (EOFError, OSError):
            if session is not None: session.cancel()
        except (ProtocolError, SessionError):
            LOG.warning("dictation request refused")
            if session is not None: session.cancel()
        finally:
            if session is not None and not session.done.is_set(): session.cancel()
            with self._active_lock:
                if self._active_session is session: self._active_session = None
            if stream is not None:
                try: stream.close()
                except OSError: pass
            try: client.close()
            except OSError: pass
            with self._clients_lock:
                self._clients.discard(client)
                self._threads.discard(threading.current_thread())
            self._prestart_slots.release()

    def _wait_final(self, client, stream, session, ingress_id, deadline):
        while not session.done.wait(0.02):
            if self._stopping.is_set(): return "cancel"
            if time.monotonic() >= deadline: return "timeout"
            readable, _, _ = select.select([client], [], [], 0)
            if readable:
                try:
                    header, body = read_packet(
                        stream, validate="command", deadline=deadline,
                        set_read_timeout=client.settimeout,
                    )
                    if (header != {"op": "cancel", "ingress_id": ingress_id}
                            or body):
                        return "cancel"
                    return "cancel"
                except (EOFError, OSError, ProtocolError):
                    return "cancel"
        return "done"

    def shutdown(self):
        self._stopping.set()
        with self._active_lock:
            session = self._active_session
        if session is not None: session.cancel()
        if self._listener is not None:
            try: self._listener.close()
            except OSError: pass
        with self._clients_lock:
            clients = tuple(self._clients)
            threads = tuple(self._threads)
        for client in clients:
            try: client.shutdown(socket.SHUT_RDWR)
            except OSError: pass
            client.close()
        for thread in threads: thread.join(timeout=1)
        self.worker.close()
        self._cleanup_socket()

    def _cleanup_socket(self):
        # ``serve`` and ``shutdown`` may reach this concurrently. Keep the
        # identity check and unlink in one local critical section so only one
        # caller can remove the socket we bound. A path replaced before this
        # section is left alone.
        with self._socket_cleanup_lock:
            identity = self._bound_identity
            if identity is None:
                return
            try:
                current = self.socket_path.lstat()
            except FileNotFoundError:
                self._bound_identity = None
                return
            if (stat.S_ISSOCK(current.st_mode)
                    and (current.st_dev, current.st_ino) == identity):
                self.socket_path.unlink()
            self._bound_identity = None


def default_model_lock(prefix=None):
    """Lock installed by the package's ``data-files`` declaration."""
    return Path(prefix if prefix is not None else sys.prefix) / "share/tunel-asr/model.lock.json"


def main(argv=None):
    parser = argparse.ArgumentParser(description="tunel local dictation service")
    parser.add_argument("--socket", required=True, type=Path)
    parser.add_argument("--model", required=True, type=Path)
    parser.add_argument("--model-lock", type=Path, default=default_model_lock())
    args = parser.parse_args(argv)
    logging.basicConfig(level=logging.INFO, format="%(levelname)s %(message)s")
    lock = json.loads(args.model_lock.read_text(encoding="utf-8"))
    verify_model(args.model, lock)
    worker = WorkerSupervisor(_make_backend, (str(args.model), lock))
    service = AsrService(args.socket, worker)
    for signum in (signal.SIGTERM, signal.SIGINT):
        signal.signal(signum, lambda _signum, _frame: service.shutdown())
    service.serve()


if __name__ == "__main__":
    main()
