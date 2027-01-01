import contextlib
import os
import subprocess
import sys
import threading
import time
from http.server import ThreadingHTTPServer

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(SCRIPT_DIR)
if REPO_ROOT not in sys.path:
    sys.path.insert(0, REPO_ROOT)

from scripts.league_api_simulator import SimState, make_handler


def sample_proc(samples: list[tuple[float, float, float]], stop_evt: threading.Event) -> None:
    ps_cmd = (
        "$p = Get-Process -Name 'league-voice-recorder' -ErrorAction SilentlyContinue | Select-Object -First 1; "
        "if ($p) { \"$($p.CPU)|$($p.WorkingSet64)|$($p.PrivateMemorySize64)\" }"
    )
    prev_cpu: float | None = None
    prev_t = time.monotonic()
    while not stop_evt.is_set():
        time.sleep(1.0)
        with contextlib.suppress(subprocess.SubprocessError, OSError, ValueError):
            out = subprocess.check_output(
                ["pwsh", "-NoProfile", "-Command", ps_cmd],
                text=True,
                stderr=subprocess.DEVNULL,
            ).strip()
            if "|" in out:
                cpu_s, ws_s, priv_s = out.split("|")
                cpu = float(cpu_s.replace(",", "."))
                ws_mb = int(ws_s) / (1024 * 1024)
                priv_mb = int(priv_s) / (1024 * 1024)
                now = time.monotonic()
                dt = max(0.1, now - prev_t)
                cpu_pct = ((cpu - prev_cpu) / dt * 100.0) if prev_cpu is not None else 0.0
                prev_cpu = cpu
                prev_t = now
                samples.append((cpu_pct, ws_mb, priv_mb))


def main() -> None:
    use_release = "--release" in sys.argv
    exe_rel = os.path.join("release" if use_release else "debug", "league-voice-recorder.exe")
    target_dir = os.environ.get("CARGO_TARGET_DIR", os.path.join(REPO_ROOT, "cargo_target"))
    exe_path = os.path.join(target_dir, exe_rel)
    if not os.path.exists(exe_path):
        exe_path = os.path.join(REPO_ROOT, "target", exe_rel)
    if not os.path.exists(exe_path):
        build_cmd = ["cargo", "build", "--bin", "league-voice-recorder"]
        if use_release:
            build_cmd.append("--release")
        subprocess.check_call(build_cmd, cwd=REPO_ROOT)

    sim = SimState(mode="record")
    with sim.lock:
        sim.game_time = -2.0
        sim.paused = False
        sim.last_tick = time.monotonic()

    server = ThreadingHTTPServer(("127.0.0.1", 2999), make_handler(sim))
    server.daemon_threads = True
    t = threading.Thread(target=server.serve_forever, daemon=True)
    t.start()
    print("[SIM] Listening on http://127.0.0.1:2999")

    env = os.environ.copy()
    env["LVR_SIMULATE_GAME"] = "1"
    cmd = [exe_path, "--headless"] if os.path.exists(exe_path) else (
        ["cargo", "run", "--release", "--", "--headless"] if use_release else ["cargo", "run", "--", "--headless"]
    )
    proc = subprocess.Popen(
        cmd,
        cwd=REPO_ROOT,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    )

    logs: list[str] = []

    def read_logs() -> None:
        if proc.stdout is None:
            return
        for line in proc.stdout:
            line = line.rstrip()
            logs.append(line)
            print(f"[APP] {line}", flush=True)

    lt = threading.Thread(target=read_logs, daemon=True)
    lt.start()

    # Wait until app finishes compiling/starting and starts polling :2999
    wait_start = time.monotonic()
    while time.monotonic() - wait_start < 240:
        with sim.lock:
            reqs = sim.requests
        if reqs > 0:
            break
        time.sleep(0.25)

    samples: list[tuple[float, float, float]] = []
    stop_evt = threading.Event()
    st = threading.Thread(target=sample_proc, args=(samples, stop_evt), daemon=True)
    st.start()

    print("\n--- PHASE 1: Live Match Recording (5s) ---")
    time.sleep(5)

    print("\n--- PHASE 2: In-Game /pause (2.5s) ---")
    sim.step()
    with sim.lock:
        sim.paused = True
    time.sleep(2.5)

    print("\n--- PHASE 3: /unpause & Resume Recording (4s) ---")
    sim.step()
    with sim.lock:
        sim.paused = False
        sim.last_tick = time.monotonic()
    time.sleep(4)

    print("\n--- PHASE 4: Match End -> Auto-Stop & MP3 Finalize (3s) ---")
    with sim.lock:
        sim.mode = "idle"
    time.sleep(3)

    print("\n--- PHASE 5: Replay Sync (1x -> 4x -> Pause -> Seek -> Stop) ---")
    with sim.lock:
        sim.mode = "replay"
        sim.game_time = 1.0
        sim.paused = False
        sim.speed = 1.0
        sim.last_tick = time.monotonic()
    time.sleep(3)

    sim.step()
    with sim.lock:
        sim.speed = 4.0
    time.sleep(2)

    sim.step()
    with sim.lock:
        sim.paused = True
    time.sleep(1.5)

    with sim.lock:
        sim.paused = False
        sim.game_time = 6.0
        sim.last_tick = time.monotonic()
    time.sleep(2)

    with sim.lock:
        sim.mode = "idle"
    time.sleep(1.5)

    stop_evt.set()
    proc.kill()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        pass
    server.server_close()

    print("\n=== LIVE SIMULATION SUMMARY ===", flush=True)
    with sim.lock:
        print(f"Total :2999 API requests served: {sim.requests}", flush=True)
    if samples:
        avg_cpu = sum(s[0] for s in samples) / len(samples)
        max_cpu = max(s[0] for s in samples)
        avg_ws = sum(s[1] for s in samples) / len(samples)
        avg_priv = sum(s[2] for s in samples) / len(samples)
        print(f"Samples: {len(samples)} | Avg CPU: {avg_cpu:.2f}% | Max CPU: {max_cpu:.2f}% | Avg WS: {avg_ws:.1f} MB | Avg Private: {avg_priv:.1f} MB", flush=True)
    os._exit(0)


if __name__ == "__main__":
    main()
