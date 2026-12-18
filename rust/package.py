"""Assemble separate preview binaries and platform-specific dependency notices on CI."""
import json
from pathlib import Path
import os
import shutil
import subprocess
import sys
import time
import psutil

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "native-preview"
BIN = ROOT / "target/release"
EXT = ".exe" if os.name == "nt" else ""
DIST.mkdir()
shutil.copy(ROOT / "LICENSE", DIST)
shutil.copy(ROOT / "docs/rust-migration.md", DIST)
shutil.copy(ROOT / ("builds/windows/DeckBridge.ico" if EXT else "builds/mac/DeckBridgeMacAgent.icns"), DIST)
for name in ("deckbridge-preview", "deck-mcp", "deck-codec", "deck-audio", "studio-probe", "legacy-probe"):
    binary = DIST / (name + EXT)
    shutil.copy2(BIN / binary.name, binary)
    if EXT:
        import pefile
        with pefile.PE(str(binary)) as pe:
            modules = [entry.dll.decode().lower() for entry in pe.DIRECTORY_ENTRY_IMPORT]
    else:
        modules = subprocess.check_output(["otool", "-L", binary], text=True).lower().splitlines()[1:]
    assert not any("python" in m or "webview" in m or "webkit" in m for m in modules), modules
    print(binary.name, binary.stat().st_size, "bytes, native imports checked")

target = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].splitlines()[0]
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1",
                                          "--locked", "--filter-platform", target]))
notices = DIST / "notices"
notices.mkdir()
with (DIST / "THIRD-PARTY.txt").open("w", encoding="utf-8") as out:
    for package in meta["packages"]:
        if not package["source"]:
            continue
        name = package["name"] + "-" + package["version"]
        print(name, package["license"], package["repository"] or "", file=out)
        base = Path(package["manifest_path"]).parent
        for pattern in ("LICENSE*", "COPYING*", "NOTICE*", "LICENCE*"):
            for item in base.glob(pattern):
                if item.is_file():
                    shutil.copyfile(item, notices / (name + "-" + item.name))
    print("Slint 1.14.1: LicenseRef-Slint-Royalty-free-2.0. See Acerca de in the top level UI.", file=out)

if sys.platform == "darwin":
    bundle = DIST / "DeckBridge Preview.app/Contents"
    (bundle / "MacOS").mkdir(parents=True)
    (bundle / "Resources").mkdir()
    import plistlib
    with (bundle / "Info.plist").open("wb") as f:
        plistlib.dump({"CFBundleExecutable": "deckbridge-preview", "CFBundleName": "DeckBridge Preview",
                       "CFBundleIdentifier": "com.juanes545.deckbridge.rustpreview",
                       "CFBundlePackageType": "APPL", "CFBundleIconFile": "DeckBridgeMacAgent.icns"}, f)
    shutil.copy2(DIST / "DeckBridgeMacAgent.icns", bundle / "Resources")
    for name in ("deckbridge-preview", "deck-audio"):
        shutil.copy2(DIST / name, bundle / "MacOS")
    subprocess.run(["codesign", "--force", "--deep", "--sign", "-", bundle.parent], check=True)
    subprocess.run([bundle / "MacOS/deckbridge-preview", "--studio-check"], check=True, timeout=70)
    subprocess.run([bundle / "MacOS/deckbridge-preview", "--smoke"], check=True, timeout=70)
    subprocess.run(["ditto", "-c", "-k", "--keepParent", DIST, ROOT / "DeckBridge-Preview-macOS.zip"], check=True)
else:
    exe = DIST / "deckbridge-preview.exe"
    subprocess.run([exe, "--studio-check"], check=True, timeout=70)
    assert subprocess.run([exe, "--studio-check", "wrong"], timeout=30).returncode != 0
    child = subprocess.Popen([exe, "--tray-smoke"])
    try:
        process = psutil.Process(child.pid)
        start = time.monotonic()
        idle, editors = [[]], []
        active = None
        while child.poll() is None and time.monotonic() - start < 180:
            try:
                descendants = process.children(recursive=True)
                assert len(descendants) <= 1, "duplicate editor"
                tree = [process, *descendants]
                sample = (round(time.monotonic()-start, 2),
                          round(sum(p.memory_full_info().uss for p in tree)/2**20, 2),
                          sum(p.num_handles() for p in tree),
                          round(sum(p.cpu_times().user+p.cpu_times().system for p in tree), 4))
                assert not any(p.net_connections("inet") for p in tree)
                if descendants:
                    if active is None:
                        active = descendants[0].pid
                        editors.append([])
                    assert descendants[0].pid == active
                    editors[-1].append(sample)
                else:
                    if active is not None:
                        idle.append([])
                        active = None
                    idle[-1].append(sample)
            except psutil.NoSuchProcess:
                pass
            time.sleep(.15)
        assert child.wait(5) == 0 and len(editors) == 6 and len(idle) == 7
        assert all(len(stage) >= 3 for stage in idle + editors)
        print("Tray only (startup, warmup, five cycles): elapsed s, private MiB, handles, CPU s",
              [stage[-1] for stage in idle])
        print("Editor tree peaks (warmup, five cycles)", [max(stage, key=lambda v: v[1]) for stage in editors])
        assert max(stage[-1][1] for stage in idle[2:]) < min(max(s[1] for s in stage) for stage in editors[1:])
    finally:
        if child.poll() is None:
            child.terminate()
            child.wait(5)
    started = time.monotonic()
    child = subprocess.Popen([DIST / "deckbridge-preview.exe", "--smoke"])
    try:
        process = psutil.Process(child.pid)
        samples = []
        while child.poll() is None and time.monotonic() - started < 50:
            try:
                tree = [process, *process.children(recursive=True)]
                samples.append((round(time.monotonic()-started, 1),
                                round(sum(p.memory_full_info().uss for p in tree)/2**20, 2),
                                sum(p.num_handles() for p in tree),
                                sum(p.cpu_times().user+p.cpu_times().system for p in tree)))
                assert not any(p.net_connections("inet") for p in tree)
            except psutil.NoSuchProcess:
                break
            time.sleep(.5)
        assert child.wait(5) == 0 and len(samples) >= 45
        print("UI smoke: elapsed s, tree private MiB, handles, CPU seconds", samples[::4])
    finally:
        if child.poll() is None:
            child.terminate()
            child.wait(5)
