"""Contract tests for the live PCM adapter; no pyatv or speaker required."""
import asyncio
import importlib.util
from pathlib import Path
import struct
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("airplay_play", Path(__file__).parents[1] / "src/sender/airplay_play.py")
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)


class Content:
    def __init__(self, data):
        self.data = data
        self.reads = []

    async def readexactly(self, size):
        self.reads.append(size)
        if len(self.data) < size:
            raise asyncio.IncompleteReadError(self.data, size)
        result, self.data = self.data[:size], self.data[size:]
        return result


class Response:
    def __init__(self, data):
        self.content = Content(data)
        self.closed = False

    def raise_for_status(self):
        pass

    def close(self):
        self.closed = True


class Session:
    def __init__(self, response):
        self.response = response
        self.closed = False
        self.url = None

    async def get(self, url):
        self.url = url
        return self.response

    async def close(self):
        self.closed = True


def header(rate=48000):
    return struct.pack("<4sI4s4sIHHIIHH4sI", b"RIFF", 0xffffffff, b"WAVE", b"fmt ", 16, 1, 2, rate, rate * 4, 4, 16, b"data", 0xffffffdb)


class LiveSourceTests(unittest.IsolatedAsyncioTestCase):
    async def test_negotiated_rate_bounded_prefill_stereo_order_and_close(self):
        response = Response(header() + b"\x34\x12\x78\x56" * 352)
        session = Session(response)
        aiohttp = SimpleNamespace(ClientTimeout=lambda **kw: kw, ClientSession=lambda **kw: session)
        with patch.dict(sys.modules, {"aiohttp": aiohttp}):
            source = await helper.LivePcmSource.open("http://127.0.0.1/radio?nonce=x", 48000, 2, 2, 1)
        self.assertIn("sample_rate_hz=48000", session.url)
        self.assertIn("nonce=x", session.url)
        self.assertEqual(response.content.reads, [44, 352 * 4])
        self.assertEqual(await source.readframes(1), b"\x12\x34\x56\x78")
        self.assertEqual(response.content.reads, [44, 352 * 4])
        await source.close()
        self.assertTrue(response.closed)
        self.assertTrue(session.closed)

    async def test_source_eof_is_an_error_instead_of_inventing_silence(self):
        source = helper.LivePcmSource(Session(None), Response(b""), 44100, b"")
        with self.assertRaisesRegex(RuntimeError, "disconnected"):
            await source.readframes(352)

    async def test_a_reassigned_address_cannot_select_a_different_receiver(self):
        wrong = SimpleNamespace(address="192.168.1.2", all_identifiers=["CC:00:00:00:00:00"], get_service=lambda _: object())
        intended = SimpleNamespace(address="192.168.1.3", all_identifiers=["AA0000000000"], get_service=lambda _: object())
        calls = []
        async def scan(_loop, **kwargs):
            calls.append(kwargs)
            return [wrong] if kwargs.get("hosts") else [intended]
        const = SimpleNamespace(Protocol=SimpleNamespace(RAOP="raop"))
        with patch.dict(sys.modules, {"pyatv": SimpleNamespace(const=const), "pyatv.const": const}):
            found = await helper.resolve_receiver("192.168.1.2", "AA:00:00:00:00:00", scan, None)
        self.assertIs(found, intended)
        self.assertEqual(len(calls), 2)

    async def test_bad_negotiated_format_closes_the_connection(self):
        response = Response(header(44100))
        session = Session(response)
        aiohttp = SimpleNamespace(ClientTimeout=lambda **kw: kw, ClientSession=lambda **kw: session)
        with patch.dict(sys.modules, {"aiohttp": aiohttp}):
            with self.assertRaisesRegex(RuntimeError, "negotiated"):
                await helper.LivePcmSource.open("http://127.0.0.1/radio", 48000, 2, 2, 500)
        self.assertTrue(session.closed)


if __name__ == "__main__":
    unittest.main()
