import asyncio
import time
import sys
from types import SimpleNamespace


async def _read_tags(_buffer):
    raise AssertionError("live WAV must not be scanned for file tags")


_metadata = SimpleNamespace(EMPTY_METADATA=object())
_audio_source = SimpleNamespace(get_buffered_io_metadata=_read_tags)
_raop = SimpleNamespace(audio_source=_audio_source, open_source=_read_tags)
protocols = SimpleNamespace(raop=_raop)
sys.modules["pyatv.protocols"] = protocols
sys.modules["pyatv.protocols.raop"] = _raop
sys.modules["pyatv.support"] = SimpleNamespace()
sys.modules["pyatv.support.metadata"] = _metadata


class _Config:
    name = "Test AirPlay Receiver"
    address = "127.0.0.1"
    all_identifiers = ["receiver"]

    def get_service(self, protocol):
        return SimpleNamespace(pairing="not-needed", credentials=None)


class StreamClient:
    context = SimpleNamespace(sample_rate=48000)

    async def _send_packet(self):
        await asyncio.sleep(0.01)
        return 480

    @property
    def rtsp(self):
        return self

    async def info(self):
        return {}


class FileStorage:
    @staticmethod
    def default_storage(loop):
        return FileStorage()

    async def load(self):
        pass


sys.modules["pyatv.protocols.raop.stream_client"] = SimpleNamespace(StreamClient=StreamClient)
sys.modules["pyatv.storage"] = SimpleNamespace()
sys.modules["pyatv.storage.file_storage"] = SimpleNamespace(FileStorage=FileStorage)
sys.modules["pyatv.const"] = SimpleNamespace(Protocol=SimpleNamespace(RAOP="raop"))


class _Audio:
    async def set_volume(self, volume):
        print(f"volume:{int(volume)}", flush=True)


class _Stream:
    async def stream_file(self, _url, metadata):
        assert metadata is _metadata.EMPTY_METADATA
        raop = _Device.settings.protocols.raop
        assert 48000 <= raop.control_port < raop.timing_port <= 48127
        _Device.metadata.started = time.monotonic()
        client = StreamClient()
        while True:
            await client._send_packet()


class _Metadata:
    started = None

    async def playing(self):
        return SimpleNamespace(
            device_state=SimpleNamespace(name="Playing" if self.started else "Idle"),
            position=0,  # Real pyatv keeps a startup snapshot; it never advances.
        )


class _Device:
    audio = _Audio()
    stream = _Stream()
    settings = SimpleNamespace(protocols=SimpleNamespace(raop=SimpleNamespace()))
    metadata = _Metadata()

    def close(self):
        pass


async def scan(_loop, hosts=None, timeout=5, storage=None):
    del hosts, timeout, storage
    return [_Config()]


const = SimpleNamespace(Protocol=SimpleNamespace(RAOP="raop"), PairingRequirement=SimpleNamespace(Disabled="disabled", Mandatory="mandatory"))


async def connect(_config, _loop, protocol, storage=None):
    assert protocol == "raop"
    return _Device()
