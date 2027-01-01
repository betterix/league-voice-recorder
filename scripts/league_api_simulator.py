#!/usr/bin/env python3
"""
scripts/league_api_simulator.py — Local League of Legends API Simulator (:2999)

Simulates Riot's local endpoints on http://127.0.0.1:2999 so you can test
League Voice Recorder's Recording Watcher and Replay Auto-Sync 100% offline:
  - LiveClientData: /liveclientdata/gamestats & /liveclientdata/allgamedata
  - Replay API:     /replay/playback

Usage:
    python scripts/league_api_simulator.py
    python scripts/league_api_simulator.py --mode record --start
    python scripts/league_api_simulator.py --mode replay --length 120
"""

import argparse
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any


class SimState:
    def __init__(self, mode: str = "idle", length: float = 1800.0) -> None:
        self.lock = threading.Lock()
        self.mode: str = mode  # "idle" | "record" | "replay"
        self.game_time: float = 0.0
        self.paused: bool = False
        self.speed: float = 1.0
        self.length: float = length
        self.last_tick: float = time.monotonic()
        self.requests: int = 0

    def step(self) -> None:
        with self.lock:
            now = time.monotonic()
            dt = now - self.last_tick
            self.last_tick = now
            if self.mode == "record" and not self.paused:
                self.game_time += dt
            elif self.mode == "replay" and not self.paused:
                self.game_time = min(self.length, self.game_time + dt * self.speed)

    def snapshot(self) -> dict[str, Any]:
        self.step()
        with self.lock:
            return {
                "mode": self.mode,
                "time": self.game_time,
                "paused": self.paused,
                "speed": self.speed,
                "length": self.length,
                "requests": self.requests,
            }


def make_handler(sim: SimState) -> type[BaseHTTPRequestHandler]:
    class LeagueApiHandler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:
            # Silence per-request HTTP spam so the interactive prompt stays clean
            pass

        def _send_json(self, code: int, payload: dict[str, Any]) -> None:
            body = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            sim.step()
            with sim.lock:
                sim.requests += 1
                mode = sim.mode
                t = round(sim.game_time, 3)
                paused = sim.paused
                speed = sim.speed
                length = sim.length

            path = self.path.split("?")[0]
            if mode == "record":
                if path == "/liveclientdata/gamestats":
                    self._send_json(200, {"gameTime": t})
                    return
                if path == "/liveclientdata/allgamedata":
                    self._send_json(200, {"gameData": {"gameTime": t}})
                    return
            elif mode == "replay" and path == "/replay/playback":
                self._send_json(
                    200,
                    {
                        "time": max(0.0, t),
                        "paused": paused,
                        "speed": speed,
                        "length": length,
                    },
                )
                return

            self._send_json(404, {"error": "Endpoint inactive in current simulator mode"})

    return LeagueApiHandler


def print_help() -> None:
    print(
        """
=== League API Simulator Commands ===
  record / countdown    Start live match recording (-5.0s countdown -> 00:00)
  start                 Start live match recording immediately at 0.0s
  replay                Switch to Replay API mode (/replay/playback)
  pause                 Pause active match or replay clock
  resume / play         Resume active match or replay clock
  seek <seconds>        Jump clock to <seconds> (e.g. seek 45)
  speed <multiplier>    Set replay speed (0.5, 1, 2, 4, 8)
  length <seconds>      Set replay total duration (default 1800)
  end / stop            Stop active match/replay (returns 404, triggers auto-stop)
  status                Show current simulator state
  help                  Show this help
  quit / exit           Shut down simulator
"""
    )


def main() -> None:
    parser = argparse.ArgumentParser(description="League of Legends Local API Simulator (:2999)")
    parser.add_argument("--port", type=int, default=2999)
    parser.add_argument("--mode", choices=["idle", "record", "replay"], default="idle")
    parser.add_argument("--start", action="store_true", help="Start unpaused immediately")
    parser.add_argument("--length", type=float, default=1800.0)
    args = parser.parse_args()

    sim = SimState(mode=args.mode, length=args.length)
    sim.paused = not args.start if args.mode != "idle" else False

    server = ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(sim))
    t = threading.Thread(target=server.serve_forever, daemon=True)
    t.start()

    print(f"🎮 League API Simulator listening on http://127.0.0.1:{args.port} (mode={sim.mode})")
    print_help()

    try:
        while True:
            raw = input("sim> ").strip()
            if not raw:
                continue
            parts = raw.split()
            cmd = parts[0].lower()

            if cmd in ("quit", "exit"):
                break
            elif cmd == "help":
                print_help()
            elif cmd == "status":
                s = sim.snapshot()
                print(f"  mode={s['mode']} time={s['time']:.2f}s paused={s['paused']} speed={s['speed']}x length={s['length']}s reqs={s['requests']}")
            elif cmd in ("record", "countdown"):
                with sim.lock:
                    sim.mode = "record"
                    sim.game_time = -5.0
                    sim.paused = False
                    sim.last_tick = time.monotonic()
                print("🔴 Live Match started at -5.0s countdown (crossing 0.000 in 5s)...")
            elif cmd == "start":
                with sim.lock:
                    sim.mode = "record"
                    sim.game_time = 0.01
                    sim.paused = False
                    sim.last_tick = time.monotonic()
                print("🔴 Live Match started at 0.01s!")
            elif cmd == "replay":
                with sim.lock:
                    sim.mode = "replay"
                    sim.game_time = 0.5
                    sim.paused = False
                    sim.speed = 1.0
                    sim.last_tick = time.monotonic()
                print("🎬 Replay mode active at 0.5s (1.0x)!")
            elif cmd == "pause":
                sim.step()
                with sim.lock:
                    sim.paused = True
                    print(f"⏸ Paused at {sim.game_time:.2f}s")
            elif cmd in ("resume", "play", "unpause"):
                sim.step()
                with sim.lock:
                    sim.paused = False
                    sim.last_tick = time.monotonic()
                    print(f"▶ Resumed at {sim.game_time:.2f}s")
            elif cmd == "seek" and len(parts) >= 2:
                val = float(parts[1])
                with sim.lock:
                    sim.game_time = val
                    sim.last_tick = time.monotonic()
                print(f"⏩ Seeked to {val:.2f}s")
            elif cmd == "speed" and len(parts) >= 2:
                spd = max(0.1, float(parts[1]))
                sim.step()
                with sim.lock:
                    sim.speed = spd
                print(f"⚡ Replay speed set to {spd}x")
            elif cmd == "length" and len(parts) >= 2:
                dur = max(1.0, float(parts[1]))
                with sim.lock:
                    sim.length = dur
                print(f"⏱ Replay length set to {dur:.1f}s")
            elif cmd in ("end", "stop"):
                with sim.lock:
                    sim.mode = "idle"
                    sim.paused = False
                print("⏹ Stopped (returning 404 -> app will auto-stop & finalize)")
            else:
                print("Unknown command. Type 'help'.")
    except (KeyboardInterrupt, EOFError):
        pass
    finally:
        server.shutdown()
        print("Simulator stopped.")


if __name__ == "__main__":
    main()
