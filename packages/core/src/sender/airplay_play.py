#!/usr/bin/env python3
"""Push a local or HTTP audio URL to an AirPlay receiver via pyatv (RAOP)."""
from __future__ import annotations

import argparse
import array
import asyncio
import os
import socket
import struct
import sys
import threading
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

AIRPLAY_UDP_PORT_MIN = 48000
AIRPLAY_UDP_PORT_MAX = 48127


def reserve_airplay_ports():
    """Reserve a distinct timing/control slot for each concurrent sender.

    A TCP bind holds the slot across helpers without occupying the UDP
    sockets pyatv opens on the same port numbers.
    """
    for control in range(AIRPLAY_UDP_PORT_MIN, AIRPLAY_UDP_PORT_MAX, 2):
        guard = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            guard.bind(("127.0.0.1", control))
            for port in (control, control + 1):
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
                    probe.bind(("", port))
            return guard, control, control + 1
        except OSError:
            guard.close()
    raise RuntimeError("No free on-air AirPlay timing/control ports (48000–48127)")


class LivePcmSource:
    """Bounded asynchronous reader for the core's streaming stereo L16 WAV.

    The core owns rate conversion. There is no generic media decoder, seek,
    EOF metadata probe, background worker, or unbounded prefetch queue here.
    """
    def __init__(self, session, response, sample_rate, initial):
        self.session = session
        self.response = response
        self.sample_rate = sample_rate
        self.channels = 2
        self.sample_size = 2
        self.duration = 0
        self.pending = memoryview(initial)

    @classmethod
    async def open(cls, url, sample_rate, channels, sample_size, buffer_ms):
        import aiohttp
        if channels != 2 or sample_size != 2:
            raise RuntimeError("AirPlay receiver requires an unsupported PCM format")
        parts = urlsplit(url)
        query = dict(parse_qsl(parts.query))
        query["sample_rate_hz"] = str(sample_rate)
        url = urlunsplit(parts._replace(query=urlencode(query)))
        timeout = aiohttp.ClientTimeout(total=None, sock_connect=5, sock_read=max(5, buffer_ms * 3 / 1000))
        session = aiohttp.ClientSession(timeout=timeout, trust_env=False)
        try:
            response = await session.get(url)
            response.raise_for_status()
            header = await response.content.readexactly(44)
            riff, _, wave, fmt, fmt_size, encoding, count, rate, _, _, bits, data, _ = struct.unpack("<4sI4s4sIHHIIHH4sI", header)
            if (riff, wave, fmt, fmt_size, encoding, count, rate, bits, data) != (b"RIFF", b"WAVE", b"fmt ", 16, 1, 2, sample_rate, 16, b"data"):
                raise RuntimeError("Live WAV format does not match the negotiated AirPlay PCM format")
            # Prebuffer one requested quantum; subsequent reads are paced by RAOP.
            initial = await response.content.readexactly(max(352, sample_rate * buffer_ms // 1000) * 4)
            return cls(session, response, sample_rate, initial)
        except BaseException:
            await session.close()
            raise

    async def get_metadata(self):
        from pyatv.support.metadata import EMPTY_METADATA
        return EMPTY_METADATA

    async def readframes(self, nframes):
        size = nframes * 4
        if len(self.pending) >= size:
            data, self.pending = self.pending[:size], self.pending[size:]
        else:
            needed = size - len(self.pending)
            try:
                extra = await self.response.content.readexactly(needed)
            except asyncio.IncompleteReadError as exc:
                raise RuntimeError("The live PCM source disconnected") from exc
            data, self.pending = self.pending.tobytes() + extra, memoryview(b"")
        # Match pyatv's RAOP AudioSource network byte order.
        samples = array.array("h")
        samples.frombytes(data)
        if sys.byteorder == "little":
            samples.byteswap()
        return samples.tobytes()

    async def close(self):
        self.response.close()
        await self.session.close()


def install_live_source(buffer_ms):
    import pyatv.protocols.raop as raop
    original = raop.open_source

    async def open_source(source, sample_rate, channels, sample_size):
        if isinstance(source, str) and source.startswith(("http://", "https://")):
            return await LivePcmSource.open(source, sample_rate, channels, sample_size, buffer_ms)
        return await original(source, sample_rate, channels, sample_size)

    raop.open_source = open_source


class PlaybackProgress:
    """One session's PCM egress and receiver control-channel evidence.

    pyatv's RAOP Metadata.playing() contains a startup position snapshot,
    so it cannot establish readiness or detect a stalled sender.
    """
    def __init__(self, buffer_ms=500):
        self.stall_timeout = max(5, buffer_ms * 3 / 1000)
        self.client = None
        self.frames = 0
        self.sample_rate = 44100
        self.last_packet = None

    def install(self):
        # Keep the single pyatv-internal hook here. Each helper owns one
        # session, and the supported pyatv version is pinned by the launcher.
        from pyatv.protocols.raop.stream_client import StreamClient
        original = StreamClient._send_packet
        progress = self

        async def send_packet(client, *args, **kwargs):
            frames = await original(client, *args, **kwargs)
            if frames > 0:
                progress.client = client
                progress.sample_rate = client.context.sample_rate
                progress.frames += frames
                progress.last_packet = asyncio.get_running_loop().time()
            return frames

        StreamClient._send_packet = send_packet

    async def supervise(self):
        loop = asyncio.get_running_loop()
        started = loop.time()
        ready = False
        while True:
            await asyncio.sleep(1)
            if self.last_packet is None:
                if loop.time() - started > 20:
                    raise RuntimeError("No audio packets sent within 20 seconds of setup")
                continue
            if loop.time() - self.last_packet > self.stall_timeout:
                raise RuntimeError("AirPlay audio sender stopped making packet progress")
            # A live UDP sender alone cannot prove the receiver is connected.
            # /info is already required by RAOP initialization on both versions.
            await asyncio.wait_for(self.client.rtsp.info(), timeout=3)
            if self.frames >= self.sample_rate:
                if not ready:
                    print(f"ON_AIR_FORMAT {self.sample_rate}", flush=True)
                    print("ON_AIR_READY", flush=True)
                    ready = True
                print(f"ON_AIR_PROGRESS {self.frames}", flush=True)


def normalized_receiver_id(value):
    return str(value).replace(":", "").replace("-", "").casefold()


async def resolve_receiver(host, device_id, scan, storage):
    from pyatv.const import Protocol
    loop = asyncio.get_running_loop()
    expected = normalized_receiver_id(device_id)
    stable_id = len(expected) == 12 and all(c in "0123456789abcdef" for c in expected)
    for hosts in ([host], None):
        options = {"timeout": 5 if hosts else 4, "storage": storage}
        if hosts:
            options["hosts"] = hosts
        found = await scan(loop, **options)
        for conf in found:
            if conf.get_service(Protocol.RAOP) is None:
                continue
            identifiers = {normalized_receiver_id(i) for i in conf.all_identifiers}
            if stable_id:
                # A DHCP address can now belong to a different device. Require
                # the stable identity, including across a multicast fallback.
                if expected in identifiers:
                    return conf
            elif str(conf.address) == host:
                return conf
    raise RuntimeError(f"No RAOP audio receiver found for {device_id or host}; refresh devices and retry")


async def apply_volume(atv, volume: float) -> None:
    try:
        await atv.audio.set_volume(volume)
    except Exception as exc:  # noqa: BLE001 — keep the active stream alive
        print(f"volume change failed: {exc}", file=sys.stderr, flush=True)


def parse_volume(line: str) -> float | None:
    try:
        return min(100.0, max(0.0, float(line.strip())))
    except ValueError:
        print(f"invalid volume command: {line.strip()}", file=sys.stderr, flush=True)
        return None


def read_volume_from_pipe(
    loop: asyncio.AbstractEventLoop, atv, pending: bytearray, stopped: asyncio.Event
) -> None:
    chunk = os.read(sys.stdin.fileno(), 4096)
    if not chunk:
        loop.remove_reader(sys.stdin.fileno())
        stopped.set()
        return
    pending.extend(chunk)
    while (newline := pending.find(b"\n")) >= 0:
        line = bytes(pending[:newline]).decode("ascii", errors="replace")
        del pending[: newline + 1]
        if line.strip() == "STOP":
            stopped.set()
        elif (volume := parse_volume(line)) is not None:
            loop.create_task(apply_volume(atv, volume))


def read_volume_commands(loop: asyncio.AbstractEventLoop, atv, stopped: asyncio.Event) -> None:
    for line in sys.stdin:
        if line.strip() == "STOP":
            loop.call_soon_threadsafe(stopped.set)
        elif (volume := parse_volume(line)) is not None:
            asyncio.run_coroutine_threadsafe(apply_volume(atv, volume), loop)
    loop.call_soon_threadsafe(stopped.set)


def install_volume_control(loop: asyncio.AbstractEventLoop, atv, stopped: asyncio.Event) -> None:
    try:
        loop.add_reader(
            sys.stdin.fileno(), read_volume_from_pipe, loop, atv, bytearray(), stopped
        )
    except (AttributeError, NotImplementedError):
        threading.Thread(target=read_volume_commands, args=(loop, atv, stopped), daemon=True).start()


async def play(host: str, url: str, volume: float | None, device_id: str = "", buffer_ms: int = 500) -> None:
    from pyatv import connect, scan, const
    from pyatv.storage.file_storage import FileStorage
    from pyatv.support.metadata import EMPTY_METADATA

    loop = asyncio.get_running_loop()
    storage = FileStorage.default_storage(loop)
    await storage.load()
    conf = await resolve_receiver(host, device_id, scan, storage)
    service = conf.get_service(const.Protocol.RAOP)
    if service.pairing == const.PairingRequirement.Disabled:
        raise RuntimeError("Receiver AirPlay access is disabled for this computer; allow access from the same network")
    if service.pairing == const.PairingRequirement.Mandatory and not service.credentials:
        raise RuntimeError("Receiver requires AirPlay pairing. Pair it with atvremote --protocol airplay pair on this host, then retry; on-air uses saved pyatv credentials")

    install_live_source(buffer_ms)

    progress = PlaybackProgress(buffer_ms)
    progress.install()
    guard, control_port, timing_port = reserve_airplay_ports()
    atv = None
    tasks = []
    try:
        atv = await connect(conf, loop, protocol=const.Protocol.RAOP, storage=storage)
        atv.settings.protocols.raop.control_port = control_port
        atv.settings.protocols.raop.timing_port = timing_port
        stopped = asyncio.Event()
        install_volume_control(loop, atv, stopped)
        tasks.append(asyncio.create_task(progress.supervise()))
        if volume is not None:
            # Let pyatv retain the requested volume through its SETUP phase.
            await atv.audio.set_volume(volume)
        # Public metadata override avoids scanning/seeking an endless WAV.
        stream = asyncio.create_task(atv.stream.stream_file(url, metadata=EMPTY_METADATA))
        stop_requested = asyncio.create_task(stopped.wait())
        tasks.extend([stream, stop_requested])
        print(f"connecting to {conf.name} {conf.address}", flush=True)
        done, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        if stop_requested not in done:
            for task in done:
                await task
            if url.startswith(("http://", "https://")):
                raise RuntimeError("The live audio source ended unexpectedly")
    finally:
        loop.remove_reader(sys.stdin.fileno()) if sys.platform != "win32" else None
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        if atv is not None:
            pending = atv.close()
            if pending:
                await asyncio.gather(*pending, return_exceptions=True)
        guard.close()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", required=True)
    parser.add_argument("--url", required=True)
    parser.add_argument("--volume", type=float, default=None)
    parser.add_argument("--device-id", default="")
    parser.add_argument("--buffer-ms", type=int, default=500)
    args = parser.parse_args()
    try:
        asyncio.run(play(args.host, args.url, args.volume, args.device_id, args.buffer_ms))
    except KeyboardInterrupt:
        return 0
    except Exception as exc:
        message = str(exc)
        if "470" in message:
            message = "Receiver rejected AirPlay authorization (HTTP 470). Check AirPlay access and saved pairing on this host"
        print(message, file=sys.stderr, flush=True)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
