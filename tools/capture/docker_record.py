"""Relay a Unix socket to the Docker socket and record every byte.

Runs on the test machine with the system Python (3.9 or later, standard
library only). Each line of the output file is a JSON object: the connection
number, the direction (`request` from the client, `response` from the daemon)
and the bytes in base64. `docker_parse.py` turns the file into fixtures.

    python3 docker_record.py LISTEN_SOCKET OUTPUT_FILE [DOCKER_SOCKET]

The relay stops on SIGTERM or SIGINT.
"""

from __future__ import annotations

import asyncio
import base64
import json
import os
import signal
import sys

DOCKER_SOCKET = "/var/run/docker.sock"
CHUNK = 65536


class Recorder:
    """Writes the relayed bytes, one JSON line per read."""

    def __init__(self, path: str) -> None:
        self.file = open(path, "a", encoding="utf-8")  # noqa: SIM115
        self.connections = 0

    def write(self, connection: int, direction: str, data: bytes) -> None:
        line = {"conn": connection, "dir": direction, "data": base64.b64encode(data).decode("ascii")}
        self.file.write(json.dumps(line) + "\n")
        self.file.flush()

    def close(self) -> None:
        self.file.close()


async def pump(
    reader: asyncio.StreamReader,
    writer: asyncio.StreamWriter,
    record: Recorder,
    connection: int,
    direction: str,
) -> None:
    """Copy until end of file, then half-close the other side."""
    while True:
        data = await reader.read(CHUNK)
        if not data:
            break
        record.write(connection, direction, data)
        writer.write(data)
        await writer.drain()
    if writer.can_write_eof():
        writer.write_eof()


async def relay(
    record: Recorder,
    docker: str,
    client_reader: asyncio.StreamReader,
    client_writer: asyncio.StreamWriter,
) -> None:
    record.connections += 1
    connection = record.connections
    daemon_reader, daemon_writer = await asyncio.open_unix_connection(docker)
    await asyncio.gather(
        pump(client_reader, daemon_writer, record, connection, "request"),
        pump(daemon_reader, client_writer, record, connection, "response"),
    )
    daemon_writer.close()
    client_writer.close()


async def main(listen: str, output: str, docker: str) -> None:
    record = Recorder(output)
    server = await asyncio.start_unix_server(lambda r, w: relay(record, docker, r, w), path=listen)
    os.chmod(listen, 0o600)
    stop = asyncio.get_running_loop().create_future()
    for signum in (signal.SIGTERM, signal.SIGINT):
        asyncio.get_running_loop().add_signal_handler(signum, stop.set_result, None)
    async with server:
        await stop
    record.close()
    os.unlink(listen)


if __name__ == "__main__":
    if len(sys.argv) not in (3, 4):
        sys.exit(__doc__)
    asyncio.run(main(sys.argv[1], sys.argv[2], sys.argv[3] if len(sys.argv) == 4 else DOCKER_SOCKET))
