#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Real-machine background end-to-end verification for Together.

Starts two isolated `oink-backend` daemons on localhost over real QUIC/mDNS-off
transports without touching the user's running Together.app, desktop Event Tap,
menu bar icons, or ~/Library/Application Support/Together directory.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parent.parent


def free_port_base() -> int:
    """Allocate a base port where port, port+1, and port+2 are unlikely to collide."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    # Ensure port + 2 fits in u16 and avoids common Ephemeral collisions.
    if port > 65500:
        return 48510
    return port


class DaemonInstance:
    def __init__(
        self,
        name: str,
        binary: Path,
        port: int,
        peer_discovery_port: int,
        *,
        home: Path | None = None,
        extra_env: dict[str, str] | None = None,
        log_dir: Path | None = None,
    ) -> None:
        self.name = name
        self.binary = binary
        self.port = port
        self.peer_discovery_port = peer_discovery_port
        self.owns_home = home is None
        self.home = home or Path(tempfile.mkdtemp(prefix=f"together-e2e-{name}-"))
        os.chmod(self.home, 0o700)
        self.log_path = (log_dir or self.home) / f"{name}.log"
        self.extra_env = extra_env or {}
        self.proc: subprocess.Popen[str] | None = None
        self.build: dict[str, str] | None = None
        self._log_file = None

    def start(self, timeout_s: float = 20.0) -> None:
        env = os.environ.copy()
        # Keep everything isolated from any installed Together.app instance.
        for key in list(env):
            if key.startswith("OINK_"):
                env.pop(key, None)
        env.update(
            {
                "OINK_HOME": str(self.home),
                "OINK_PORT": str(self.port),
                "OINK_BIND_LOCALHOST": "1",
                "OINK_MDNS": "off",
                "OINK_BEACON": "1",
                "OINK_BEACON_PORTS": str(self.peer_discovery_port),
                "OINK_NO_DESKTOP_INPUT": "1",
                "OINK_NO_STATUS_ICON": "1",
                "OINK_PASTEBOARD": f"together-e2e-{self.name}-{os.getpid()}",
                "OINK_DEVICE_NAME": f"E2E-{self.name}",
                "RUST_LOG": env.get("RUST_LOG", "info,oink_agent=debug,together_video=debug"),
            }
        )
        env.update(self.extra_env)

        self._log_file = open(self.log_path, "a", encoding="utf-8")
        self.proc = subprocess.Popen(
            [str(self.binary), "--ui-start-backend"],
            env=env,
            stdout=self._log_file,
            stderr=subprocess.STDOUT,
            text=True,
        )

        ipc_file = self.home / "ipc.json"
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(
                    f"[{self.name}] daemon exited early with code {self.proc.returncode}; log:\n{self.tail_log()}"
                )
            if ipc_file.exists():
                try:
                    data = json.loads(ipc_file.read_text(encoding="utf-8"))
                    if "path" in data and "token" in data:
                        self._discover_build()
                        return
                except (OSError, json.JSONDecodeError):
                    pass
            time.sleep(0.1)
        raise TimeoutError(f"[{self.name}] timed out waiting for {ipc_file}; log:\n{self.tail_log()}")

    def _endpoint(self) -> tuple[str, str]:
        data = json.loads((self.home / "ipc.json").read_text(encoding="utf-8"))
        return data["path"], data["token"]

    def _raw_request(self, payload: dict[str, Any], timeout_s: float = 15.0) -> dict[str, Any]:
        sock_path, token = self._endpoint()
        envelope = dict(payload)
        envelope["token"] = token
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(timeout_s)
            sock.connect(sock_path)
            sock.sendall((json.dumps(envelope) + "\n").encode("utf-8"))
            chunks: list[bytes] = []
            while True:
                buf = sock.recv(65536)
                if not buf:
                    break
                chunks.append(buf)
                if b"\n" in buf:
                    break
        line = b"".join(chunks).decode("utf-8", errors="replace").splitlines()[0]
        return json.loads(line)

    def _discover_build(self) -> None:
        reply = self._raw_request({"hello": True})
        if "ok" in reply and isinstance(reply["ok"], dict) and "build" in reply["ok"]:
            self.build = reply["ok"]["build"]
            return
        if reply.get("closing") == "build_mismatch" and isinstance(reply.get("backend"), dict):
            self.build = reply["backend"]
            return
        raise RuntimeError(f"[{self.name}] unexpected hello response: {reply}")

    def call(self, method: str, params: dict[str, Any] | None = None, timeout_s: float = 15.0) -> Any:
        call_obj: dict[str, Any] = {"method": method}
        if params is not None:
            call_obj["params"] = params
        reply = self._raw_request(
            {
                "build": self.build,
                "client_id": [1] * 16,
                "call": call_obj,
            },
            timeout_s=timeout_s,
        )
        if "err" in reply:
            raise RuntimeError(f"[{self.name}] RPC {method} failed: {reply['err']}")
        return reply.get("ok")

    def open_event_stream(self, timeout_s: float = 15.0) -> socket.socket:
        sock_path, token = self._endpoint()
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(timeout_s)
        sock.connect(sock_path)
        sock.sendall(
            (
                json.dumps(
                    {
                        "token": token,
                        "build": self.build,
                        "client_id": [1] * 16,
                        "subscribe": True,
                    }
                )
                + "\n"
            ).encode("utf-8")
        )
        # Consume initial {"ok": ...} acknowledgement line
        buf = b""
        while b"\n" not in buf:
            chunk = sock.recv(4096)
            if not chunk:
                raise RuntimeError(f"[{self.name}] event stream closed before ack")
            buf += chunk
        ack = json.loads(buf.splitlines()[0].decode("utf-8"))
        if "err" in ack:
            sock.close()
            raise RuntimeError(f"[{self.name}] subscribe rejected: {ack}")
        return sock

    def stop(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            try:
                if (self.home / "ipc.json").exists():
                    self._raw_request({"stop": True}, timeout_s=5.0)
            except Exception:
                pass
            try:
                self.proc.wait(timeout=8.0)
            except subprocess.TimeoutExpired:
                self.proc.terminate()
                try:
                    self.proc.wait(timeout=3.0)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    self.proc.wait(timeout=3.0)
        if self._log_file is not None:
            self._log_file.close()
            self._log_file = None
        if self.owns_home and self.home.exists():
            shutil.rmtree(self.home, ignore_errors=True)

    def tail_log(self, lines: int = 60) -> str:
        if not self.log_path.exists():
            return "<no log>"
        content = self.log_path.read_text(encoding="utf-8", errors="replace").splitlines()
        return "\n".join(content[-lines:])


def wait_until(desc: str, fn, timeout_s: float = 20.0, interval_s: float = 0.2):
    deadline = time.monotonic() + timeout_s
    last_exc: Exception | None = None
    while time.monotonic() < deadline:
        try:
            res = fn()
            if res:
                return res
        except Exception as exc:  # noqa: BLE001
            last_exc = exc
        time.sleep(interval_s)
    if last_exc is not None:
        raise TimeoutError(f"Timed out waiting for {desc}: {last_exc}") from last_exc
    raise TimeoutError(f"Timed out waiting for {desc}")


def check_cgwindow_owned_by(pid: int) -> list[dict[str, Any]]:
    swift_code = (
        "import CoreGraphics\n"
        "import Foundation\n"
        f"let target = Int32({pid})\n"
        "let arr = (CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as? [[String: Any]]) ?? []\n"
        "var out: [[String: Any]] = []\n"
        "for w in arr {\n"
        "  if let owner = w[kCGWindowOwnerPID as String] as? Int32, owner == target {\n"
        "    let bounds = (w[kCGWindowBounds as String] as? [String: Any]) ?? [:]\n"
        "    let width = (bounds[\"Width\"] as? Double) ?? 0\n"
        "    let height = (bounds[\"Height\"] as? Double) ?? 0\n"
        "    if width > 50 && height > 50 {\n"
        "      out.append([\"name\": (w[kCGWindowName as String] as? String) ?? \"\", \"width\": width, \"height\": height, \"onscreen\": (w[kCGWindowIsOnscreen as String] as? Bool) ?? false])\n"
        "    }\n"
        "  }\n"
        "}\n"
        "let data = try JSONSerialization.data(withJSONObject: out)\n"
        "print(String(data: data, encoding: .utf8)!)\n"
    )
    proc = subprocess.run(["swift", "-e", swift_code], capture_output=True, text=True, timeout=20, check=True)
    return json.loads(proc.stdout.strip() or "[]")


def ensure_binary(skip_build: bool) -> Path:
    binary = ROOT / "target" / "debug" / "oink-backend"
    if not skip_build or not binary.exists():
        print("[STEP] Building debug oink-backend...")
        subprocess.run(
            ["cargo", "build", "-p", "oink-agent", "--bin", "oink-backend"],
            cwd=ROOT,
            check=True,
        )
    if not binary.exists():
        raise FileNotFoundError(f"Missing binary: {binary}")
    return binary


def pair_daemons(a: DaemonInstance, b: DaemonInstance) -> tuple[str, str]:
    a_id = a.call("overview")["this_device"]["id"]
    b_id = b.call("overview")["this_device"]["id"]

    # Prefer nearby discovery if already present; otherwise query B's localhost
    # socket directly and use the resulting PreparedQuery target.
    nearby_rows = a.call("nearby").get("rows", [])
    if any(r["device"] == b_id for r in nearby_rows):
        target: dict[str, Any] = {"type": "nearby_device", "device": b_id}
    else:
        op_id = str(uuid.uuid4())
        sub = a.open_event_stream(timeout_s=15.0)
        try:
            a.call(
                "query_pairing_address",
                {
                    "operation_id": op_id,
                    "generation": "1",
                    "ip": "127.0.0.1",
                    "port": b.port,
                },
            )
            found_peer: dict[str, Any] | None = None
            buf = b""
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline:
                chunk = sub.recv(65536)
                if not chunk:
                    break
                buf += chunk
                while b"\n" in buf:
                    raw_line, buf = buf.split(b"\n", 1)
                    if not raw_line.strip():
                        continue
                    msg = json.loads(raw_line.decode("utf-8", errors="replace"))
                    ev = msg.get("event")
                    if not isinstance(ev, dict):
                        continue
                    if ev.get("type") == "address_query_finished" and ev.get("data", {}).get("operation_id") == op_id:
                        res = ev["data"]["result"]
                        if res.get("type") != "found":
                            raise RuntimeError(f"query_pairing_address returned problem: {res}")
                        found_peer = res["peer"]
                        break
                if found_peer is not None:
                    break
            if found_peer is None:
                raise TimeoutError("Timed out waiting for address_query_finished")
            target = {
                "type": "prepared_query",
                "query_id": found_peer["query_id"],
                "generation": found_peer["generation"],
            }
        finally:
            sub.close()

    started = a.call(
        "start_pairing",
        {
            "operation_id": str(uuid.uuid4()),
            "target": target,
        },
    )
    if isinstance(started, dict) and started.get("type") == "problem":
        raise RuntimeError(f"start_pairing problem: {started}")
    pair_id = started["pair_id"]

    req = wait_until(
        "incoming pairing request on B",
        lambda: next((r for r in b.call("pairings").get("requests", []) if r["id"] == pair_id), None),
        timeout_s=12.0,
    )
    acc = b.call("accept_pairing", {"pair_id": pair_id, "expected_revision": req["revision"]})
    if isinstance(acc, dict) and acc.get("type") == "problem":
        raise RuntimeError(f"accept_pairing problem: {acc}")

    def read_code() -> str | None:
        try:
            view = a.call("pairing_code", {"pair_id": pair_id})
            code = view.get("six_digits")
            return code if code else None
        except Exception:
            return None

    code = wait_until("6-digit pairing code on A", read_code, timeout_s=12.0)

    def submit_when_ready() -> bool:
        sess = next((s for s in b.call("pairings").get("sessions", []) if s["id"] == pair_id), None)
        if not sess or sess.get("phase") != 2:
            return False
        res = b.call(
            "submit_pairing_code",
            {
                "pair_id": pair_id,
                "expected_revision": sess["revision"],
                "attempt": 1,
                "code": code,
            },
        )
        if isinstance(res, dict) and res.get("type") == "problem":
            return False
        return True

    wait_until("submit pairing code on B", submit_when_ready, timeout_s=12.0)

    wait_until(
        "active peer link between A and B",
        lambda: any(m["device"]["id"] == b_id and m.get("reachable") and m.get("link") is not None for m in a.call("group").get("members", [])),
        timeout_s=15.0,
    )
    return a_id, b_id


def wait_link_ready(a: DaemonInstance, peer_id: str) -> None:
    wait_until(
        f"reconnected link to {peer_id[:8]}",
        lambda: any(
            m["device"]["id"] == peer_id and m.get("reachable") and m.get("link") is not None
            for m in a.call("group").get("members", [])
        ),
        timeout_s=18.0,
    )


def run_e2e(skip_build: bool, keep_logs: bool) -> None:
    binary = ensure_binary(skip_build)
    base_a = free_port_base()
    base_b = base_a + 10
    if base_b > 65500:
        base_b = base_a - 10

    a_home = Path(tempfile.mkdtemp(prefix="together-e2e-a-"))
    b_home = Path(tempfile.mkdtemp(prefix="together-e2e-b-"))
    log_dir = Path(tempfile.mkdtemp(prefix="together-e2e-logs-")) if keep_logs else None

    a = DaemonInstance(
        "A",
        binary,
        base_a,
        base_b + 1,
        home=a_home,
        extra_env={"OINK_VIDEO_FALLBACK_SYNTHETIC": "1"},
        log_dir=log_dir,
    )
    b = DaemonInstance(
        "B",
        binary,
        base_b,
        base_a + 1,
        home=b_home,
        extra_env={"OINK_VIDEO_FALLBACK_SYNTHETIC": "1"},
        log_dir=log_dir,
    )

    try:
        a.start()
        b.start()
        a_id, b_id = pair_daemons(a, b)
        print(f"[PASS] Pair & QUIC link established ({a_id[:8]} <-> {b_id[:8]})")

        # (b) CGVirtualDisplay lifecycle on B
        vd_before = b.call("virtual_displays")
        if vd_before["support"]["supported"]:
            created = b.call(
                "create_virtual_display",
                {
                    "name": "Together E2E Display",
                    "width": 1280,
                    "height": 720,
                    "refresh_hz": 60,
                    "hidpi": False,
                },
            )
            assert len(created["displays"]) == 1, f"expected 1 virtual display, got {created}"
            vd_id = created["displays"][0]["id"]
            assert created["displays"][0]["display_id"] > 0
            removed = b.call("remove_virtual_display", {"id": vd_id})
            assert len(removed["displays"]) == 0, f"expected 0 virtual displays after remove, got {removed}"
            print(f"[PASS] CGVirtualDisplay create/remove verified (display_id={created['displays'][0]['display_id']})")
        else:
            print(f"[SKIP] CGVirtualDisplay unsupported: {vd_before['support']['detail']}")

        # (c) Remote window enumeration over QUIC
        b.call("refresh_remote_windows", {"peer": a_id})  # sanity self/peer call
        a.call("refresh_remote_windows", {"peer": b_id})
        windows = wait_until(
            "remote_windows populated on A",
            lambda: a.call("remote_windows", {"peer": b_id}) or None,
            timeout_s=12.0,
        )
        print(f"[PASS] Remote window enumeration received {len(windows)} windows over QUIC")

        # (d) Fullscreen Screen View + Native VideoWindow + Dedup + Fullscreen Toggle + Close
        opened = a.call("open_screen_view", {"peer": b_id, "fps": 30})
        sid = opened["session_id"]
        streaming = wait_until(
            "screen view streaming with >= 5 decoded frames",
            lambda: next(
                (
                    s
                    for s in a.call("screen_views")
                    if s["session_id"] == sid and s["phase"] == "streaming" and s["frames_decoded"] >= 5
                ),
                None,
            ),
            timeout_s=15.0,
        )
        assert streaming["width"] > 0 and streaming["height"] > 0

        assert a.proc is not None
        cg_windows = check_cgwindow_owned_by(a.proc.pid)
        assert len(cg_windows) >= 1, f"expected native VideoWindow in CGWindowList for pid {a.proc.pid}, got {cg_windows}"

        # Dedup check: opening same peer again must return same session_id
        opened_again = a.call("open_screen_view", {"peer": b_id})
        assert opened_again["session_id"] == sid, f"expected deduped session_id {sid}, got {opened_again}"
        assert len(a.call("screen_views")) == 1

        # Fullscreen toggle
        a.call("set_screen_view_fullscreen", {"session_id": sid, "fullscreen": True})
        wait_until(
            "fullscreen flag true",
            lambda: next((s for s in a.call("screen_views") if s["session_id"] == sid and s.get("fullscreen")), None),
            timeout_s=5.0,
        )
        a.call("set_screen_view_fullscreen", {"session_id": sid, "fullscreen": False})
        time.sleep(0.5)

        a.call("close_screen_view", {"session_id": sid})
        wait_until(
            "screen view closed",
            lambda: len([s for s in a.call("screen_views") if s["phase"] in ("connecting", "streaming")]) == 0,
            timeout_s=6.0,
        )
        print(
            f"[PASS] Fullscreen ScreenView streamed {streaming['frames_decoded']} frames "
            f"({streaming['width']}x{streaming['height']}), CGWindow count={len(cg_windows)}, dedup/fullscreen/close OK"
        )

        # (e) Single-window screen view
        target_win = next((w for w in windows if w["width"] >= 100 and w["height"] >= 100), windows[0])
        w_sess = a.call(
            "open_screen_view",
            {
                "peer": b_id,
                "window_id": target_win["window_id"],
                "window_title": target_win["title"],
                "fps": 24,
            },
        )
        w_sid = w_sess["session_id"]
        w_stream = wait_until(
            "single-window screen view streaming >= 3 frames",
            lambda: next(
                (
                    s
                    for s in a.call("screen_views")
                    if s["session_id"] == w_sid
                    and s["phase"] == "streaming"
                    and s["frames_decoded"] >= 3
                    and s.get("window_id") == target_win["window_id"]
                ),
                None,
            ),
            timeout_s=15.0,
        )
        print(
            f"[PASS] Single-window ScreenView streamed {w_stream['frames_decoded']} frames "
            f"for window_id={target_win['window_id']} ({target_win['app_name']})"
        )

        # (f) Task switcher step, live JPEG thumbnail, commit & cancel
        def switcher_with_thumb():
            a.call("task_switcher_step", {"reverse": False})
            st = a.call("task_switcher_state")
            items = st.get("items", [])
            has_win = any(it.get("mode") == "window" for it in items)
            has_thumb = any((it.get("thumbnail") or "").startswith("data:image/jpeg;base64,") for it in items if it.get("device") == b_id)
            return st if (st.get("open") and len(items) >= 2 and has_win and has_thumb) else None

        st = wait_until("task switcher open with window item and JPEG thumbnail", switcher_with_thumb, timeout_s=10.0, interval_s=0.4)
        win_idx = next(i for i, it in enumerate(st["items"]) if it.get("mode") == "window")
        a.call("task_switcher_commit", {"index": win_idx})
        assert a.call("task_switcher_state")["open"] is False
        a.call("task_switcher_step", {"reverse": True})
        assert a.call("task_switcher_state")["open"] is True
        a.call("task_switcher_cancel")
        assert a.call("task_switcher_state")["open"] is False
        a.call("close_screen_view", {"session_id": w_sid})
        print(f"[PASS] TaskSwitcher verified ({len(st['items'])} items, live JPEG thumbnail present, commit & cancel OK)")

        # (g) Permission-denied failure surfacing (phase == "failed")
        b.stop()
        b_denied = DaemonInstance(
            "B-denied",
            binary,
            base_b,
            base_a + 1,
            home=b_home,
            extra_env={"OINK_VIDEO_FORCE_PERMISSION_DENIED": "1"},
            log_dir=log_dir,
        )
        try:
            b_denied.start()
            wait_link_ready(a, b_id)
            fail_sess = a.call("open_screen_view", {"peer": b_id})
            f_sid = fail_sess["session_id"]
            failed = wait_until(
                "screen view failed state with localized error",
                lambda: next(
                    (s for s in a.call("screen_views") if s["session_id"] == f_sid and s["phase"] == "failed"),
                    None,
                ),
                timeout_s=12.0,
            )
            err_msg = failed.get("error") or ""
            assert "屏幕录制" in err_msg and "权限" in err_msg, f"unexpected error message: {err_msg}"
            print(f"[PASS] Permission-denied failure cleanly surfaced: {err_msg}")
        finally:
            b_denied.stop()

        print("[ALL PASS] Real-machine E2E suite completed successfully.")
    except Exception:
        print("\n=== Daemon A tail ===", file=sys.stderr)
        print(a.tail_log(), file=sys.stderr)
        print("\n=== Daemon B tail ===", file=sys.stderr)
        print(b.tail_log(), file=sys.stderr)
        raise
    finally:
        a.stop()
        b.stop()
        if not keep_logs:
            shutil.rmtree(a_home, ignore_errors=True)
            shutil.rmtree(b_home, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Run Together real-machine local 2-daemon E2E tests")
    parser.add_argument("--skip-build", action="store_true", help="Skip cargo build before running")
    parser.add_argument("--keep-logs", action="store_true", help="Keep temporary OINK_HOME and logs on exit")
    args = parser.parse_args()
    run_e2e(skip_build=args.skip_build, keep_logs=args.keep_logs)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
