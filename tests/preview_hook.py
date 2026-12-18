"""PyInstaller runtime hook used only by the Studio branch installer on hosted CI."""
import os
import sys

if os.environ.get("DECKBRIDGE_CI_PREVIEW") == "1" and "--multiprocessing-fork" in sys.argv:
    sys.stderr = open(os.path.join(os.environ["RUNNER_TEMP"], "companion-stderr.txt"), "a", encoding="utf-8", buffering=1)


def install_probe():
    import ctypes
    import json
    import threading
    import time
    import traceback
    from pathlib import Path

    import psutil
    import windows_tray

    log = Path(os.environ["RUNNER_TEMP"]) / "desktop-measurements.json"
    metrics = []
    parent = psutil.Process()
    tracked = set()
    polls = threading.Event()
    loaded = threading.Event()
    original = windows_tray.WindowsTray.run

    def observe(tray):
        # The main script may be __main__ rather than the imported module.
        handler = sys.modules["__main__"].Handler
        original_get = handler.do_GET

        def count(request):
            try:
                original_get(request)
            except Exception:
                metrics.append({"error": traceback.format_exc()})
                raise
            if request.path == "/ui":
                loaded.set()
            if request.path == "/api/status":
                polls.set()

        handler.do_GET = count

        def tree():
            processes = [parent] + parent.children(recursive=True)
            tracked.update(processes[1:])
            return processes

        def snapshot():
            cpu = {}
            private = rss = web = 0
            for p in tree():
                try:
                    times = p.cpu_times()
                    cpu[p.pid] = times.user + times.system
                    memory = p.memory_full_info()
                    private += memory.uss
                    rss += memory.rss
                    web += p.name().lower() == "msedgewebview2.exe"
                except psutil.NoSuchProcess:
                    continue
            return cpu, private, rss, web

        def measure(phase):
            start = time.monotonic()
            before = snapshot()[0]
            time.sleep(4)
            after, private, rss, web = snapshot()
            duration = time.monotonic() - start
            cpu = sum(max(0, t - before.get(pid, 0)) for pid, t in after.items())
            metrics.append(dict(phase=phase, private_mib=round(private / 2**20, 2),
                                rss_mib=round(rss / 2**20, 2), cpu_one_core_pct=round(100 * cpu / duration, 2),
                                duration_s=round(duration, 2), processes=len(after), webview=web))
            if ("open" in phase) != (web > 0):
                raise RuntimeError("Unexpected WebView process count")

        def wait_clean():
            for _ in range(100):
                if not any(p.is_running() for p in tracked):
                    return
                time.sleep(.1)
            raise RuntimeError("A captured child remained after close")

        def exercise():
            try:
                for _ in range(100):
                    if tray._icon.visible:
                        break
                    time.sleep(.1)
                else:
                    raise RuntimeError("Tray did not become visible")
                measure("idle")
                for attempt in (1, 2):
                    polls.clear()
                    loaded.clear()
                    start = time.monotonic()
                    tray.open_window_clicked(tray._icon, None)
                    if not polls.wait(25):
                        raise RuntimeError(f"No status poll: UI fetched={loaded.is_set()}, child={tray._window.exitcode}, "
                                           f"processes={[p.name() for p in tree()]}")
                    latency = round((time.monotonic() - start) * 1000)
                    measure(f"open{attempt}")
                    metrics[-1]["first_status_ms"] = latency
                    child = tray._window
                    user = ctypes.windll.user32
                    callback = ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p)

                    @callback
                    def close_window(hwnd, unused):
                        pid = ctypes.c_ulong()
                        handle = ctypes.c_void_p(hwnd)
                        user.GetWindowThreadProcessId(handle, ctypes.byref(pid))
                        if pid.value == child.pid and user.IsWindowVisible(handle):
                            user.PostMessageW(handle, 0x10, 0, 0)
                        return True

                    user.EnumWindows(close_window, 0)
                    child.join(12)
                    if child.exitcode != 0:
                        raise RuntimeError(f"Window exit code {child.exitcode}")
                    wait_clean()
                    measure(f"closed{attempt}")
            except Exception:
                metrics.append({"error": traceback.format_exc()})
            finally:
                log.write_text(json.dumps(metrics, indent=2), encoding="utf-8")
                tray.quit_clicked(tray._icon, None)

        threading.Thread(target=exercise, daemon=True).start()
        original(tray)

    windows_tray.WindowsTray.run = observe


if (sys.argv[1:] == ["--desktop-test"] and os.environ.get("GITHUB_ACTIONS") == "true"
        and os.environ.get("DECKBRIDGE_CI_PREVIEW") == "1"):
    install_probe()
