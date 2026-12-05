"""Throwaway: dump every thread (Python and native) and the bridge's state
when a test runs longer than HANGDUMP_SECONDS."""
import faulthandler
import os
import subprocess
import sys
import threading
import time

import pytest

SECONDS = float(os.environ.get("HANGDUMP_SECONDS", "20"))
OUT = os.environ.get("HANGDUMP_DIR", "/tmp/hangdump")


def _dump(nodeid):
    os.makedirs(OUT, exist_ok=True)
    path = os.path.join(OUT, f"hang-{os.getpid()}-{int(time.time())}.txt")
    with open(path, "w") as f:
        f.write(f"test {nodeid} pid {os.getpid()} worker {os.environ.get('PYTEST_XDIST_WORKER')}\n")
        try:
            from protocore._rs import native
            f.write("== bridge state ==\n" + native._bridge_state() + "\n")
            f.write("== runtime_info ==\n" + repr(dict(native.runtime_info())) + "\n")
        except Exception as e:  # noqa: BLE001
            f.write(f"bridge state failed: {e!r}\n")
        try:
            import asyncio, gc
            for obj in gc.get_objects():
                if isinstance(obj, asyncio.AbstractEventLoop):
                    sel = getattr(obj, "_selector", None)
                    fds = sorted(sel.get_map().keys()) if sel is not None and not obj.is_closed() else None
                    f.write(f"loop {obj!r} closed={obj.is_closed()} running={obj.is_running()} ready={len(getattr(obj, '_ready', []))} fds={fds}\n")
        except Exception as e:  # noqa: BLE001
            f.write(f"loops failed: {e!r}\n")
        f.write("== python threads ==\n")
        f.flush()
        faulthandler.dump_traceback(file=f, all_threads=True)
        f.write("\n== native threads ==\n")
        f.flush()
    pid = str(os.getpid())
    if sys.platform == "darwin":
        cmd = ["sudo", "-n", "lldb", "-p", pid, "--batch", "-o", "bt all", "-o", "detach"]
    else:
        cmd = ["sudo", "-n", "gdb", "-p", pid, "-batch", "-ex", "thread apply all bt"]
    try:
        out = subprocess.run(cmd, capture_output=True, text=True, timeout=120)
        native_text = out.stdout + out.stderr
    except Exception as e:  # noqa: BLE001
        native_text = f"native dump failed: {e!r}"
    with open(path, "a") as f:
        f.write(native_text)
        try:
            from protocore._rs import native
            f.write("\n== bridge state again ==\n" + native._bridge_state() + "\n")
        except Exception as e:  # noqa: BLE001
            f.write(f"bridge state failed: {e!r}\n")
    sys.stderr.write(f"HANGDUMP written {path}\n")


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_call(item):
    timer = threading.Timer(SECONDS, _dump, args=(item.nodeid,))
    timer.daemon = True
    timer.start()
    try:
        yield
    finally:
        timer.cancel()
