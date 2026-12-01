"""`scripts/inspect_nwjs_runtime.py` 的单元测试。"""

from __future__ import annotations

import base64
import binascii
import hashlib
import http.server
import json
import shutil
import signal
import socket
import struct
import subprocess
import sys
import threading
import time
import zlib
from collections.abc import Generator
from contextlib import contextmanager
from pathlib import Path
from typing import Any, cast
from unittest.mock import MagicMock, patch
from urllib.parse import quote

import inspect_nwjs_runtime as inw
import pytest


def _make_png_bytes(width: int = 80, height: int = 64) -> bytes:
    def chunk(tag: bytes, payload: bytes) -> bytes:
        crc = binascii.crc32(payload, binascii.crc32(tag)) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    raw_scanlines = b"".join(b"\x00" + (b"\x10\x20\x30" * width) for _ in range(height))
    idat = zlib.compress(raw_scanlines)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def _create_bracketed_mv_game(root: Path) -> Path:
    www = root / "www"
    (www / "data").mkdir(parents=True, exist_ok=True)
    (www / "save").mkdir(parents=True, exist_ok=True)
    (www / "js").mkdir(parents=True, exist_ok=True)
    (www / "data" / "System.json").write_text(json.dumps({"gameTitle": "TestGame"}), encoding="utf-8")
    (www / "save" / "file1.rpgsave").write_text("secret-save", encoding="utf-8")
    (www / "js" / "rpg_core.js").write_text("// mv", encoding="utf-8")
    (www / "index.html").write_text("<html><title>TestGame</title></html>", encoding="utf-8")
    (root / "package.json").write_text(json.dumps({"name": "mv", "main": "www/index.html"}), encoding="utf-8")
    (root / "Game.exe").write_bytes(b"MZfake")
    (root / "notification_helper.exe").write_bytes(b"MZhelper")
    (root / "nwjc.exe").write_bytes(b"MZnwjc")
    (root / "payload.exe").write_bytes(b"MZpayload")
    return root


def _create_mz_game(root: Path) -> Path:
    (root / "data").mkdir(parents=True, exist_ok=True)
    (root / "js").mkdir(parents=True, exist_ok=True)
    (root / "data" / "System.json").write_text(
        json.dumps({"gameTitle": "MZTitle", "advanced": {"mainFontFilename": "mplus.woff"}}),
        encoding="utf-8",
    )
    (root / "js" / "rmmz_core.js").write_text("// mz", encoding="utf-8")
    (root / "index.html").write_text("<html><title>MZTitle</title></html>", encoding="utf-8")
    (root / "package.json").write_text(
        json.dumps(
            {
                "name": "mz",
                "main": "index.html",
                "chromium-args": "--force-color-profile=srgb --disable-devtools",
            }
        ),
        encoding="utf-8",
    )
    (root / "Game.exe").write_bytes(b"MZfake")
    (root / "notification_helper.exe").write_bytes(b"MZhelper")
    return root


def _ws_recv_frame(conn: socket.socket) -> tuple[int, bytes]:
    def read_exact(n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = conn.recv(n - len(buf))
            if not chunk:
                raise EOFError("意外到达流末尾 (EOF)")
            buf.extend(chunk)
        return bytes(buf)

    b1, b2 = read_exact(2)
    opcode = b1 & 0x0F
    masked = bool(b2 & 0x80)
    length = b2 & 0x7F
    if length == 126:
        length = int(struct.unpack(">H", read_exact(2))[0])
    elif length == 127:
        length = int(struct.unpack(">Q", read_exact(8))[0])
    mask_key = read_exact(4) if masked else b""
    payload = read_exact(length)
    if masked:
        payload = bytes(b ^ mask_key[i % 4] for i, b in enumerate(payload))
    return opcode, payload


def _ws_send_frame(conn: socket.socket, opcode: int, payload: bytes, *, fin: bool = True) -> None:
    first = (0x80 if fin else 0x00) | (opcode & 0x0F)
    length = len(payload)
    header = bytearray([first])
    if length < 126:
        header.append(length)
    elif length <= 0xFFFF:
        header.append(126)
        header.extend(struct.pack(">H", length))
    else:
        header.append(127)
        header.extend(struct.pack(">Q", length))
    conn.sendall(bytes(header) + payload)


@contextmanager
def _mock_cdp_server(
    *,
    entry_path: Path,
    eval_payload: dict[str, Any] | None = None,
    eval_sequence: list[dict[str, Any]] | None = None,
    method_log: list[str] | None = None,
    inject_console_error: bool = False,
    png_bytes: bytes | None = None,
) -> Generator[int]:
    file_url = "file:///" + quote(entry_path.resolve().as_posix(), safe="/:")
    eval_index = 0
    eval_lock = threading.Lock()
    default_payload = (
        eval_payload if eval_payload is not None else (eval_sequence[-1] if eval_sequence else {})
    )

    class _CdpRequestHandler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            if self.path == "/json/list":
                server_port = cast(http.server.HTTPServer, self.server).server_port
                body = json.dumps(
                    [
                        {
                            "id": "page-1",
                            "type": "page",
                            "title": str(default_payload.get("title", "MockGame")),
                            "url": file_url,
                            "webSocketDebuggerUrl": f"ws://127.0.0.1:{server_port}/devtools/page/page-1",
                        }
                    ]
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return

            if (
                self.path.startswith("/devtools/page/")
                and self.headers.get("Upgrade", "").casefold() == "websocket"
            ):
                key = self.headers["Sec-WebSocket-Key"]
                ws_guid = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
                accept = base64.b64encode(hashlib.sha1((key + ws_guid).encode("ascii")).digest()).decode(
                    "ascii"
                )
                self.wfile.write(
                    (
                        "HTTP/1.1 101 Switching Protocols\r\n"
                        "Upgrade: websocket\r\n"
                        "Connection: Upgrade\r\n"
                        f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
                    ).encode("ascii")
                )
                self.wfile.flush()
                assert isinstance(self.connection, socket.socket)
                self._serve_ws(self.connection)
                return

            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()

        def _serve_ws(self, client: socket.socket) -> None:
            nonlocal eval_index
            client.settimeout(5.0)
            while True:
                try:
                    opcode, payload = _ws_recv_frame(client)
                except EOFError, OSError:
                    break
                if opcode == 0x8:
                    _ws_send_frame(client, 0x8, b"")
                    break
                if opcode != 0x1:
                    continue
                req = json.loads(payload.decode("utf-8"))
                req_id = req["id"]
                method = req["method"]
                if method_log is not None:
                    method_log.append(str(method))

                if method == "Runtime.enable":
                    _ws_send_frame(client, 0x9, b"ping")
                    pong_op, _ = _ws_recv_frame(client)
                    assert pong_op == 0xA
                    if inject_console_error:
                        ev = json.dumps(
                            {
                                "method": "Runtime.consoleAPICalled",
                                "params": {"type": "error", "args": [{"value": "BoomError"}]},
                            }
                        ).encode("utf-8")
                        _ws_send_frame(client, 0x1, ev)

                result: dict[str, Any] = {}
                if method == "Runtime.evaluate":
                    if eval_sequence:
                        with eval_lock:
                            idx = min(eval_index, len(eval_sequence) - 1)
                            eval_index += 1
                            cur_payload = eval_sequence[idx]
                    else:
                        cur_payload = default_payload
                    result = {"result": {"type": "object", "value": cur_payload}}
                elif method == "Page.captureScreenshot":
                    raw_png = png_bytes if png_bytes is not None else _make_png_bytes()
                    result = {"data": base64.b64encode(raw_png).decode("ascii")}

                resp_bytes = json.dumps({"id": req_id, "result": result}).encode("utf-8")
                mid = max(1, len(resp_bytes) // 2)
                _ws_send_frame(client, 0x1, resp_bytes[:mid], fin=False)
                _ws_send_frame(client, 0x0, resp_bytes[mid:], fin=True)

        def log_message(self, format: str, *args: object) -> None:
            return

    http_server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _CdpRequestHandler)
    http_port = int(http_server.server_address[1])
    http_thread = threading.Thread(target=http_server.serve_forever, daemon=True)
    http_thread.start()
    try:
        yield http_port
    finally:
        http_server.shutdown()
        http_server.server_close()
        http_thread.join(timeout=2.0)


def test_layout_and_isolated_workspace_with_brackets_and_mz_devtools(tmp_path: Path) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "[kimochi] バニー")
    mv_layout = inw.discover_runtime_layout(mv_dir)
    assert mv_layout.flavor == "mv"
    assert mv_layout.executable_path.name == "Game.exe"
    assert mv_layout.main_html_path == (mv_dir / "www" / "index.html").resolve()

    temp_root = tmp_path / "iso_mv"
    eff_root, eff_entry, eff_exe, profile_dir, stripped = inw.prepare_isolated_workspace(
        mv_layout,
        temp_root=temp_root,
        in_place=False,
    )
    assert eff_root.name == "[kimochi] バニー"
    assert eff_entry.is_file()
    assert eff_exe.is_file()
    assert profile_dir.is_dir()
    assert stripped is False
    assert not (eff_root / "www" / "save").exists()

    mz_dir = _create_mz_game(tmp_path / "mz_game")
    mz_layout = inw.discover_runtime_layout(mz_dir)
    assert mz_layout.flavor == "mz"

    # 隔离模式下, 仅从临时副本中移除 --disable-devtools。
    mz_temp = tmp_path / "iso_mz"
    eff_mz_root, _, _, _, mz_stripped = inw.prepare_isolated_workspace(
        mz_layout,
        temp_root=mz_temp,
        in_place=False,
    )
    assert mz_stripped is True
    temp_pkg = json.loads((eff_mz_root / "package.json").read_text(encoding="utf-8"))
    assert "--disable-devtools" not in temp_pkg["chromium-args"]
    orig_pkg = json.loads((mz_dir / "package.json").read_text(encoding="utf-8"))
    assert "--disable-devtools" in orig_pkg["chromium-args"]

    # --in-place 原地模式下, 绝不修改 package.json。
    in_place_temp = tmp_path / "in_place_prof"
    _, _, _, _, in_place_stripped = inw.prepare_isolated_workspace(
        mz_layout,
        temp_root=in_place_temp,
        in_place=True,
    )
    assert in_place_stripped is False
    assert (
        "--disable-devtools"
        in json.loads((mz_dir / "package.json").read_text(encoding="utf-8"))["chromium-args"]
    )

    ext_targets = [
        inw.CdpTarget(
            target_id="bg",
            target_type="background_page",
            title="rmmz-game",
            url="chrome-extension://abc/_generated_background_page.html",
            websocket_url="ws://127.0.0.1:9222/devtools/page/bg",
        ),
        inw.CdpTarget(
            target_id="main",
            target_type="page",
            title="MZTitle",
            url="chrome-extension://abc/index.html",
            websocket_url="ws://127.0.0.1:9222/devtools/page/main",
        ),
    ]
    matched = inw.match_cdp_target(
        ext_targets,
        expected_game_root=mz_dir,
        expected_entry=mz_dir / "index.html",
    )
    assert matched is not None
    assert matched.target_id == "main"


def test_cdp_inspection_with_url_encoded_brackets_and_screenshot(tmp_path: Path) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "[kimochi] バニー")
    entry = mv_dir / "www" / "index.html"
    screenshot_out = tmp_path / "shot.png"
    snap = {
        "readyState": "complete",
        "title": "バニー",
        "scene": "Scene_Title",
        "booted": True,
        "fonts": [{"family": "GameFont", "status": "loaded", "weight": "normal", "style": "normal"}],
        "fontChecks": {"GameFont": True, "rmmzMainFont": False, "rmmzNumberFont": False},
        "glyphFallback": "unverified",
        "viewport": {
            "innerWidth": 816,
            "innerHeight": 624,
            "devicePixelRatio": 1,
            "canvasWidth": 816,
            "canvasHeight": 624,
            "scrollWidth": 816,
            "scrollHeight": 624,
            "overflowX": False,
            "overflowY": False,
        },
        "runtimeErrors": [],
    }
    with _mock_cdp_server(entry_path=entry, eval_payload=snap) as port:
        data, exit_code = inw.run_cdp_inspection(
            port=port,
            expected_game_root=mv_dir,
            expected_entry=entry,
            timeout=5.0,
            screenshot_path=screenshot_out,
        )
    assert exit_code == 0
    assert data["booted"] is True
    assert data["scene"] == "Scene_Title"
    assert data["glyph_fallback"] == "unverified"
    assert screenshot_out.is_file()
    assert data["screenshot"]["width"] == 80
    assert data["screenshot"]["height"] == 64


def test_cdp_console_error_and_corrupt_png_rejection(tmp_path: Path) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "mv_err")
    entry = mv_dir / "www" / "index.html"
    snap: dict[str, Any] = {
        "readyState": "complete",
        "title": "ErrGame",
        "scene": "Scene_Title",
        "booted": True,
        "fonts": [],
        "fontChecks": {},
        "glyphFallback": "unverified",
        "viewport": {},
        "runtimeErrors": [],
    }
    with _mock_cdp_server(entry_path=entry, eval_payload=snap, inject_console_error=True) as port:
        data, exit_code = inw.run_cdp_inspection(
            port=port,
            expected_game_root=mv_dir,
            expected_entry=entry,
            timeout=5.0,
            screenshot_path=None,
        )
    assert exit_code == 1
    assert len(data["console_errors"]) == 1
    assert "BoomError" in data["console_errors"][0]["message"]

    with pytest.raises(inw.CliError) as exc_info:
        inw.validate_png_bytes(_make_png_bytes(width=16, height=16))
    assert exc_info.value.code == "screenshot_too_small"

    with pytest.raises(inw.CliError) as bad_crc:
        inw.validate_png_bytes(b"\x89PNG\r\n\x1a\n" + b"corrupt")
    assert bad_crc.value.code == "invalid_png"


def test_cli_mocked_popen_keep_temp_and_sigint(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "[kimochi] CLI")
    mock_proc = MagicMock()
    mock_proc.pid = 424242
    mock_proc.wait.return_value = 0

    created_temp: Path | None = None

    def _fake_cdp(**kwargs: Any) -> tuple[dict[str, Any], int]:
        nonlocal created_temp
        created_temp = Path(kwargs["expected_game_root"]).parent
        return (
            {
                "title": "MockCLI",
                "scene": "Scene_Title",
                "booted": True,
                "fonts": [],
                "font_checks": {},
                "glyph_fallback": "unverified",
                "viewport": {},
                "runtime_errors": [],
                "console_errors": [],
                "screenshot": None,
            },
            0,
        )

    with (
        patch.object(inw.subprocess, "Popen", return_value=mock_proc) as popen_mock,
        patch.object(inw, "run_cdp_inspection", side_effect=_fake_cdp),
    ):
        code = inw.main(["inspect", "--game-dir", str(mv_dir), "--json"])
        payload = json.loads(capsys.readouterr().out)
        assert code == 0
        assert payload["ok"] is True
        launched_cmd = popen_mock.call_args.args[0]
        assert "--remote-debugging-address=127.0.0.1" in launched_cmd
        assert any(arg.startswith("--remote-debugging-port=") for arg in launched_cmd)
        assert any(arg.startswith("--user-data-dir=") for arg in launched_cmd)
        assert created_temp is not None
        assert not created_temp.exists()

    # 验证收到 SIGINT 时返回 130、输出合法 JSON, 并清理临时目录。
    sig_temp: Path | None = None

    def _sigint_cdp(**kwargs: Any) -> tuple[dict[str, Any], int]:
        nonlocal sig_temp
        sig_temp = Path(kwargs["expected_game_root"]).parent
        raise KeyboardInterrupt

    with (
        patch.object(inw.subprocess, "Popen", return_value=mock_proc),
        patch.object(inw, "run_cdp_inspection", side_effect=_sigint_cdp),
    ):
        sig_code = inw.main(["inspect", "--game-dir", str(mv_dir), "--json"])
        sig_payload = json.loads(capsys.readouterr().out)
        assert sig_code == 130
        assert sig_payload["exit_code"] == 130
        assert sig_payload["error"]["code"] == "cancelled"
        assert sig_temp is not None
        assert not sig_temp.exists()


def test_cli_validation_error_json(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    missing = tmp_path / "missing_game"
    code = inw.main(["inspect", "--game-dir", str(missing), "--json"])
    payload = json.loads(capsys.readouterr().out)
    assert code == 2
    assert payload["ok"] is False
    assert payload["exit_code"] == 2
    assert payload["error"]["code"] == "invalid_game_dir"


def test_immediate_child_exit_short_circuits(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "mv_early_exit")
    real_popen = subprocess.Popen

    def _spawn_exiting(*_args: Any, **kwargs: Any) -> subprocess.Popen[bytes]:
        kwargs.pop("creationflags", None)
        return real_popen(
            [sys.executable, "-c", "raise SystemExit(7)"],
            cwd=kwargs.get("cwd"),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

    started = time.monotonic()
    with patch.object(inw.subprocess, "Popen", side_effect=_spawn_exiting):
        code = inw.main(["inspect", "--game-dir", str(mv_dir), "--timeout", "30", "--json"])
    elapsed = time.monotonic() - started
    payload = json.loads(capsys.readouterr().out)
    assert code == 1
    assert payload["error"]["code"] == "process_exited_early"
    assert payload["error"]["details"]["returncode"] == 7
    assert elapsed < 2.5


def test_cdp_target_timeout_reports_port_bound_and_process_alive(tmp_path: Path) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "mv_non_sdk")
    port = inw.reserve_loopback_port()
    with pytest.raises(inw.CliError) as exc_info:
        inw.run_cdp_inspection(
            port=port,
            expected_game_root=mv_dir,
            expected_entry=mv_dir / "www" / "index.html",
            timeout=0.3,
            screenshot_path=None,
            poll_process=lambda: None,
        )
    err = exc_info.value
    assert err.code == "cdp_target_timeout"
    assert err.details == {"port": port, "port_bound": False, "process_alive": True}
    assert "非 SDK" in err.message


def test_live_sigint_with_real_child_process(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "[kimochi] sigint")
    real_popen = subprocess.Popen
    spawned: list[subprocess.Popen[bytes]] = []
    temp_dirs: list[Path] = []
    before_handler = signal.getsignal(signal.SIGINT)

    def _spawn_sleeping(*_args: Any, **kwargs: Any) -> subprocess.Popen[bytes]:
        cwd = kwargs.get("cwd")
        if isinstance(cwd, str):
            temp_dirs.append(Path(cwd).parent)
        proc = real_popen(
            [sys.executable, "-c", "import time; time.sleep(30)"],
            cwd=cwd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=kwargs.get("creationflags", 0),
        )
        spawned.append(proc)
        return proc

    timer = threading.Timer(0.25, lambda: signal.raise_signal(signal.SIGINT))
    started = time.monotonic()
    timer.start()
    try:
        with patch.object(inw.subprocess, "Popen", side_effect=_spawn_sleeping):
            code = inw.main(["inspect", "--game-dir", str(mv_dir), "--timeout", "30", "--json"])
    finally:
        timer.cancel()
        for proc in spawned:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=2.0)

    elapsed = time.monotonic() - started
    payload = json.loads(capsys.readouterr().out)
    assert code == 130
    assert payload["exit_code"] == 130
    assert payload["error"]["code"] == "cancelled"
    assert elapsed < 2.0
    assert len(spawned) == 1
    assert spawned[0].poll() is not None
    assert len(temp_dirs) == 1
    assert not temp_dirs[0].exists()
    assert signal.getsignal(signal.SIGINT) is before_handler


def test_cdp_connection_socket_read_interruptible_by_sigint() -> None:
    ready = threading.Event()
    stop_server = threading.Event()

    class _SilentWsHandler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            key = self.headers["Sec-WebSocket-Key"]
            ws_guid = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
            accept = base64.b64encode(hashlib.sha1((key + ws_guid).encode("ascii")).digest()).decode("ascii")
            self.wfile.write(
                (
                    "HTTP/1.1 101 Switching Protocols\r\n"
                    "Upgrade: websocket\r\n"
                    "Connection: Upgrade\r\n"
                    f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
                ).encode("ascii")
            )
            self.wfile.flush()
            ready.set()
            stop_server.wait(timeout=5.0)

        def log_message(self, format: str, *args: object) -> None:
            return

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _SilentWsHandler)
    port = int(server.server_address[1])
    srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
    srv_thread.start()

    def _handle_sigint(_signum: int, _frame: Any) -> Any:
        raise KeyboardInterrupt

    prev_handler = signal.getsignal(signal.SIGINT)
    signal.signal(signal.SIGINT, _handle_sigint)
    conn: inw.CdpConnection | None = None
    timer: threading.Timer | None = None
    try:
        conn = inw.CdpConnection(f"ws://127.0.0.1:{port}/devtools/page/silent", timeout=5.0)
        assert ready.wait(timeout=2.0)
        timer = threading.Timer(0.2, lambda: signal.raise_signal(signal.SIGINT))
        started = time.monotonic()
        timer.start()
        with pytest.raises(KeyboardInterrupt):
            conn.call("Runtime.evaluate", timeout=10.0)
        elapsed = time.monotonic() - started
        assert elapsed < 1.5
    finally:
        if timer is not None:
            timer.cancel()
        signal.signal(signal.SIGINT, prev_handler)
        stop_server.set()
        if conn is not None:
            conn.close()
        server.shutdown()
        server.server_close()
        srv_thread.join(timeout=2.0)


def test_atomic_write_bytes_cleans_tmp_on_replace_error(tmp_path: Path) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "mv_atomic_shot")
    entry = mv_dir / "www" / "index.html"
    shot_dir = tmp_path / "shots"
    shot_dir.mkdir()
    target = shot_dir / "shot.png"
    snap: dict[str, Any] = {
        "readyState": "complete",
        "title": "ShotErr",
        "scene": "Scene_Title",
        "booted": True,
        "fonts": [],
        "fontChecks": {},
        "glyphFallback": "unverified",
        "viewport": {},
        "runtimeErrors": [],
    }
    with (
        _mock_cdp_server(entry_path=entry, eval_payload=snap) as port,
        patch.object(Path, "replace", side_effect=OSError("locked")),
        pytest.raises(OSError, match="locked"),
    ):
        inw.run_cdp_inspection(
            port=port,
            expected_game_root=mv_dir,
            expected_entry=entry,
            timeout=5.0,
            screenshot_path=target,
            settle_ms=0,
        )
    assert list(shot_dir.iterdir()) == []


def test_settle_ms_waits_after_boot_and_reports_canvas_metrics(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "mv_settle")
    entry = mv_dir / "www" / "index.html"
    screenshot_out = tmp_path / "settled.png"
    methods: list[str] = []

    seq: list[dict[str, Any]] = [
        {
            "readyState": "interactive",
            "title": "SettleGame",
            "scene": "Scene_Boot",
            "booted": False,
            "fonts": [],
            "loadedFonts": [],
            "drawnTextSamples": [],
            "pixelOverflows": [],
            "graphicsErrors": [],
            "runtimeErrors": [],
        },
        {
            "readyState": "complete",
            "title": "SettleGame",
            "scene": "Scene_Title",
            "booted": True,
            "fonts": [{"family": "GameFont", "status": "loaded", "weight": "normal", "style": "normal"}],
            "loadedFonts": [
                {
                    "loader": "Graphics.loadFont",
                    "family": "GameFont",
                    "url": "fonts/sc.otf",
                    "status": "loaded",
                }
            ],
            "drawnTextSamples": [],
            "pixelOverflows": [],
            "graphicsErrors": [],
            "runtimeErrors": [],
        },
        {
            "readyState": "complete",
            "title": "SettleGame",
            "scene": "Scene_Title",
            "booted": True,
            "fonts": [{"family": "GameFont", "status": "loaded", "weight": "normal", "style": "normal"}],
            "loadedFonts": [
                {
                    "loader": "Graphics.loadFont",
                    "family": "GameFont",
                    "url": "fonts/sc.otf",
                    "status": "loaded",
                }
            ],
            "hooksInstalled": {
                "bitmapDrawText": True,
                "windowDrawText": True,
                "windowDrawTextEx": True,
                "graphicsLoadFont": True,
                "fontManagerLoad": False,
                "graphicsPrintError": True,
                "graphicsPrintLoadingError": True,
            },
            "drawnTextSamples": [
                {
                    "kind": "Window_Base.drawText",
                    "text": "开始新游戏",
                    "scene": "Scene_Title",
                    "context": "Window_TitleCommand",
                    "measuredWidth": 120,
                    "maxWidth": 200,
                }
            ],
            "pixelOverflows": [
                {
                    "kind": "Window_Base.drawText",
                    "text": "非常非常长的按钮文本溢出测试",
                    "scene": "Scene_Title",
                    "context": "Window_TitleCommand",
                    "measuredWidth": 280,
                    "maxWidth": 200,
                    "overflowPx": 80,
                }
            ],
            "graphicsErrors": [],
            "viewport": {"innerWidth": 816, "innerHeight": 624, "canvasWidth": 816, "canvasHeight": 624},
            "runtimeErrors": [],
        },
    ]

    started = time.monotonic()
    with _mock_cdp_server(entry_path=entry, eval_sequence=seq, method_log=methods) as port:
        data, exit_code = inw.run_cdp_inspection(
            port=port,
            expected_game_root=mv_dir,
            expected_entry=entry,
            timeout=5.0,
            screenshot_path=screenshot_out,
            settle_ms=180,
        )
    elapsed = time.monotonic() - started

    assert exit_code == 0
    assert elapsed >= 0.16
    assert data["settle_ms"] == 180
    assert data["loaded_fonts"][0]["loader"] == "Graphics.loadFont"
    assert len(data["drawn_text_samples"]) == 1
    assert len(data["pixel_overflows"]) == 1
    assert data["pixel_overflows"][0]["overflowPx"] == 80
    assert data["graphics_errors"] == []
    assert screenshot_out.is_file()
    # 离开 Scene_Boot 后必须再执行一次 Runtime.evaluate 采样, 然后才调用 Page.captureScreenshot
    eval_positions = [idx for idx, m in enumerate(methods) if m == "Runtime.evaluate"]
    shot_pos = methods.index("Page.captureScreenshot")
    assert len(eval_positions) == 3
    assert eval_positions[-1] < shot_pos

    # 校验负 --settle-ms 参数被拒绝 -> 退出码 2
    bad_code = inw.main(["inspect", "--game-dir", str(mv_dir), "--settle-ms", "-5", "--json"])
    bad_payload = json.loads(capsys.readouterr().out)
    assert bad_code == 2
    assert bad_payload["error"]["code"] == "invalid_settle_ms"


def test_graphics_errors_cause_failure_exit_code(tmp_path: Path) -> None:
    mv_dir = _create_bracketed_mv_game(tmp_path / "mv_gfx_err")
    entry = mv_dir / "www" / "index.html"
    snap: dict[str, Any] = {
        "readyState": "complete",
        "title": "GfxErr",
        "scene": "Scene_Title",
        "booted": True,
        "fonts": [],
        "loadedFonts": [],
        "drawnTextSamples": [],
        "pixelOverflows": [],
        "graphicsErrors": [
            {
                "source": "Graphics.printLoadingError",
                "url": "img/system/IconSet.png",
                "message": "Failed to load img/system/IconSet.png",
            }
        ],
        "runtimeErrors": [],
    }
    with _mock_cdp_server(entry_path=entry, eval_payload=snap) as port:
        data, exit_code = inw.run_cdp_inspection(
            port=port,
            expected_game_root=mv_dir,
            expected_entry=entry,
            timeout=5.0,
            screenshot_path=None,
            settle_ms=0,
        )
    assert exit_code == 1
    assert len(data["graphics_errors"]) == 1
    assert "IconSet.png" in data["graphics_errors"][0]["message"]


def test_observer_js_canvas_hooks_and_pixel_overflow_behavior() -> None:
    # 静态确认核心 Hook 点存在且不再输出 HTML scrollWidth 溢出假指标
    js_src = inw.OBSERVER_JS
    for expected_hook in (
        "Bitmap.prototype",
        "Window_Base.prototype",
        "drawTextEx",
        "Graphics",
        "loadFont",
        "FontManager",
        "printError",
        "printLoadingError",
        "measureTextWidth",
        "pixelOverflows",
        "drawnTextSamples",
        "loadedFonts",
        "graphicsErrors",
    ):
        assert expected_hook in js_src
    assert "scrollWidth" not in js_src
    assert "overflowX" not in js_src

    node_exe = shutil.which("node")
    if node_exe is None:
        pytest.skip("本机未安装 node, 跳过 _OBSERVER_JS 实时沙箱执行验证")

    harness = r"""
const intervals = [];
const listeners = {};
const docFonts = [
  { family: '"GameFont"', status: "loaded", weight: "normal", style: "normal" },
  { family: "rmmz-mainfont", status: "loaded", weight: "normal", style: "normal" },
];
docFonts.check = () => true;

global.document = {
  readyState: "loading",
  title: "HookTestGame",
  fonts: docFonts,
  getElementById: () => null,
  querySelector: (sel) => (sel === "canvas" ? { width: 816, height: 624 } : null),
};
global.window = {
  innerWidth: 816,
  innerHeight: 624,
  devicePixelRatio: 1,
  addEventListener: (ev, fn) => { listeners[ev] = fn; },
  setInterval: (fn, _ms) => { intervals.push(fn); return intervals.length; },
  clearInterval: () => {},
  Graphics: {
    loadFont(name, url) { return [name, url]; },
    printError(name, message) { return [name, message]; },
    printLoadingError(url) { return url; },
  },
  FontManager: {
    load(family, filename) { return [family, filename]; },
  },
  Bitmap: function Bitmap(w, h) {
    this.width = w;
    this.height = h;
    this.fontFace = "GameFont";
    this.fontSize = 24;
  },
  SceneManager: {
    _scene: { constructor: { name: "Scene_Title" } },
  },
};
window.Bitmap.prototype.measureTextWidth = function(text) { return String(text).length * 20; };
window.Bitmap.prototype.drawText = function() { return "bitmap-ok"; };

const observerFn = new Function("return " + process.env.ATT_OBSERVER_JS);
const snap1 = observerFn();

// 模拟延迟加载 Window_Base, 验证轮询挂载生效
window.Window_Base = function Window_Base(cw) {
  this._cw = cw;
  this.contents = new window.Bitmap(cw, 200);
};
window.Window_Base.prototype.contentsWidth = function() { return this._cw; };
window.Window_Base.prototype.textWidth = function(text) { return String(text).length * 20; };
window.Window_Base.prototype.drawText = function() { return "win-ok"; };
window.Window_Base.prototype.drawTextEx = function() { return 42; };
document.readyState = "complete";
for (const tick of intervals) tick();

// 触发各类只读 Hook
window.Graphics.loadFont("GameFont", "fonts/sc.otf");
window.FontManager.load("rmmz-mainfont", "sc.otf");
const bmp = new window.Bitmap(300, 64);
bmp.drawText("短字", 0, 0, 200);
bmp.drawText("短字", 0, 0, 200); // 重复绘制应去重
bmp.drawText("超长标题超出上限宽度", 0, 0, 80); // 10*20=200 > 80 -> overflow 120

const win = new window.Window_Base(120);
win.drawText("状态栏文字超长", 0, 0, 80); // 7*20=140 > 80 -> overflow 60
win.drawTextEx("正常行\n第二行非常长超过窗口内容宽度", 0, 0); // 13*20=260 > 120 -> overflow 140
window.Graphics.printError("TypeError", "mock failure");
window.Graphics.printLoadingError("audio/bgm/Title.ogg");

const snap2 = window.__ATT_NW_OBSERVER__.snapshot();
process.stdout.write(JSON.stringify({ snap1, snap2 }));
"""
    env = {"ATT_OBSERVER_JS": js_src}
    proc = subprocess.run(
        [node_exe, "-e", harness],
        capture_output=True,
        text=True,
        encoding="utf-8",
        env={**__import__("os").environ, **env},
        check=True,
        timeout=10,
    )
    res = json.loads(proc.stdout)
    snap2 = res["snap2"]
    assert all(snap2["hooksInstalled"].values())
    assert {(f["loader"], f["family"], f["status"]) for f in snap2["loadedFonts"]} == {
        ("Graphics.loadFont", "GameFont", "loaded"),
        ("FontManager.load", "rmmz-mainfont", "loaded"),
    }
    # 去重抽样: "短字" 仅记录 1 次
    short_samples = [s for s in snap2["drawnTextSamples"] if s["text"] == "短字"]
    assert len(short_samples) == 1
    assert len(snap2["drawnTextSamples"]) == 4

    # 像素越界检出全部 3 处且不误报 "短字"
    overflow_map = {item["kind"]: item for item in snap2["pixelOverflows"]}
    assert set(overflow_map.keys()) == {
        "Bitmap.drawText",
        "Window_Base.drawText",
        "Window_Base.drawTextEx",
    }
    assert overflow_map["Bitmap.drawText"]["overflowPx"] == 120
    assert overflow_map["Window_Base.drawText"]["overflowPx"] == 60
    assert overflow_map["Window_Base.drawTextEx"]["overflowPx"] == 160
    assert not any(item["text"] == "短字" for item in snap2["pixelOverflows"])

    assert {e["source"] for e in snap2["graphicsErrors"]} == {
        "Graphics.printError",
        "Graphics.printLoadingError",
    }
    assert "scrollWidth" not in snap2["viewport"]
    assert snap2["viewport"]["canvasWidth"] == 816
