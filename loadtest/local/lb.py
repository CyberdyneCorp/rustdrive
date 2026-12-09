#!/usr/bin/env python3
"""A round-robin TCP load balancer for the local load-test cluster (cluster.sh).

Each client connection goes to the next backend; a backend that refuses the connection (a node
restarting) is skipped for that connection. When every backend refuses, the client connection
is closed, as a Kubernetes Service with no ready endpoint would. Bytes pass through untouched.

    lb.py --listen 127.0.0.1:18480 127.0.0.1:18481 127.0.0.1:18482
"""

from __future__ import annotations

import argparse
import asyncio
import itertools
import sys

BUFFER = 256 * 1024


def address(text: str) -> tuple[str, int]:
    host, _, port = text.rpartition(":")
    if not host or not port.isdigit():
        raise argparse.ArgumentTypeError(f"expected HOST:PORT, got {text!r}")
    return host, int(port)


async def pipe(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
    try:
        while data := await reader.read(BUFFER):
            writer.write(data)
            await writer.drain()
    except (ConnectionError, OSError):
        pass
    finally:
        writer.close()


class Balancer:
    def __init__(self, backends: list[tuple[str, int]]):
        self.backends = backends
        self.turn = itertools.cycle(range(len(backends)))

    async def connect(self):
        for _ in self.backends:
            host, port = self.backends[next(self.turn)]
            try:
                return await asyncio.open_connection(host, port)
            except OSError:
                continue
        return None

    async def handle(self, client_reader, client_writer) -> None:
        backend = await self.connect()
        if backend is None:
            client_writer.close()
            return
        backend_reader, backend_writer = backend
        await asyncio.gather(
            pipe(client_reader, backend_writer), pipe(backend_reader, client_writer)
        )


async def serve(listen: tuple[str, int], backends: list[tuple[str, int]]) -> None:
    balancer = Balancer(backends)
    server = await asyncio.start_server(balancer.handle, *listen)
    async with server:
        await server.serve_forever()


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--listen", required=True, type=address)
    parser.add_argument("backends", nargs="+", type=address)
    args = parser.parse_args(argv)
    try:
        asyncio.run(serve(args.listen, args.backends))
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
