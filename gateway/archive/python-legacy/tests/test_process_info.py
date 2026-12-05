import socket
import subprocess
import sys
import time

import pytest

from router.process_info import (
    ProcessAttributor,
    describe_pid,
    executable_path,
    pids_for_local_port,
)


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS-only socket attribution")
def test_socket_peer_port_attribution():
    server = socket.socket()
    server.bind(("127.0.0.1", 0))
    server.listen(1)
    port = server.getsockname()[1]
    code = (
        "import socket,sys,time;"
        "s=socket.create_connection(('127.0.0.1',int(sys.argv[1])));"
        "time.sleep(5)"
    )
    client = subprocess.Popen([sys.executable, "-c", code, str(port)])
    try:
        conn, peer = server.accept()
        try:
            pids = pids_for_local_port(peer[1])
            assert client.pid in pids, (client.pid, pids)
            info = describe_pid(client.pid)
            assert info is not None
            assert info.executable
            assert info.pid == client.pid
        finally:
            conn.close()
    finally:
        client.terminate()
        client.wait(timeout=5)
        server.close()


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS-only libproc")
def test_executable_path_uses_libproc():
    path = executable_path(__import__("os").getpid())
    assert path.endswith("Python") or "python" in path.lower()


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS-only attribution")
def test_attributor_cache():
    attributor = ProcessAttributor(cache_ttl=10)
    # Closed/unknown port must return None without raising.
    assert attributor.by_local_port(1) is None
