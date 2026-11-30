"""Stateless, non-invasive NW.js runtime inspector for RPG Maker MV/MZ via loopback CDP."""

from __future__ import annotations

import argparse
import base64
import binascii
import contextlib
import ctypes
import hashlib
import json
import math
import re
import secrets
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import zlib
from collections.abc import Callable, Iterator, Sequence
from ctypes import wintypes
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal, NoReturn, cast
from urllib.parse import unquote, urlsplit

type EngineFlavor = Literal["mv", "mz"]
type JsonDict = dict[str, Any]

EXIT_SUCCESS = 0
EXIT_FATAL = 1
EXIT_VALIDATION = 2
EXIT_CANCELLED = 130

_IGNORED_EXES: frozenset[str] = frozenset(
    {
        "notification_helper.exe",
        "nwjc.exe",
        "payload.exe",
        "crashpad_handler.exe",
        "unins000.exe",
    }
)

_WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
_RECV_SLICE_SECONDS = 0.25
_PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
_PNG_BITS_PER_PIXEL: dict[tuple[int, int], int] = {
    (0, 1): 1,
    (0, 2): 2,
    (0, 4): 4,
    (0, 8): 8,
    (0, 16): 16,
    (2, 8): 24,
    (2, 16): 48,
    (3, 1): 1,
    (3, 2): 2,
    (3, 4): 4,
    (3, 8): 8,
    (4, 8): 16,
    (4, 16): 32,
    (6, 8): 32,
    (6, 16): 64,
}
_CHROME_DEVTOOLS_FLAG_RE = re.compile(r"(?:^|\s)--disable-devtools(?=\s|$)")

_OBSERVER_JS = r"""(() => {
  if (window.__ATT_NW_OBSERVER__) {
    return window.__ATT_NW_OBSERVER__.snapshot();
  }
  const state = {
    runtimeErrors: [],
    consoleErrors: [],
    fontsLoaded: [],
  };
  const clean = (v) => (v == null ? "" : String(v));
  const recordRuntime = (source, message) => {
    state.runtimeErrors.push({ source, message: clean(message) });
  };
  window.addEventListener("error", (ev) => {
    const msg = ev && ev.message ? ev.message : "window error";
    recordRuntime("window.error", msg);
  });
  window.addEventListener("unhandledrejection", (ev) => {
    const reason = ev && ev.reason ? (ev.reason.message || ev.reason) : "unhandled rejection";
    recordRuntime("unhandledrejection", reason);
  });
  const patchErrorHooks = () => {
    const g = window.Graphics;
    if (g && typeof g.printError === "function" && !g.__attPatched) {
      const origPrint = g.printError;
      g.printError = function(name, message) {
        recordRuntime("Graphics.printError", clean(name) + ": " + clean(message));
        return origPrint.apply(this, arguments);
      };
      if (typeof g.printLoadingError === "function") {
        const origLoad = g.printLoadingError;
        g.printLoadingError = function(url) {
          recordRuntime("Graphics.printLoadingError", "Failed to load " + clean(url));
          return origLoad.apply(this, arguments);
        };
      }
      g.__attPatched = true;
    }
  };
  const readErrorPrinter = () => {
    const el = document.getElementById("ErrorPrinter") || document.getElementById("errorPrinter");
    if (!el) return null;
    const text = (el.innerText || el.textContent || "").trim();
    return text || null;
  };
  const snapshot = () => {
    patchErrorHooks();
    const ep = readErrorPrinter();
    if (ep && !state.runtimeErrors.some((e) => e.source === "ErrorPrinter" && e.message === ep)) {
      state.runtimeErrors.push({ source: "ErrorPrinter", message: ep });
    }
    const sm = window.SceneManager;
    const sceneObj = sm && sm._scene ? sm._scene : null;
    const sceneName = sceneObj && sceneObj.constructor ? sceneObj.constructor.name : null;
    const booted = Boolean(sceneName && sceneName !== "Scene_Boot");
    const fonts = [];
    if (document.fonts) {
      for (const f of document.fonts) {
        fonts.push({
          family: clean(f.family),
          status: clean(f.status),
          weight: clean(f.weight),
          style: clean(f.style),
        });
      }
    }
    const checkFont = (family) => {
      if (!document.fonts || typeof document.fonts.check !== "function") return null;
      try {
        return Boolean(document.fonts.check('16px "' + family.replace(/"/g, '\\"') + '"'));
      } catch (_e) {
        return null;
      }
    };
    const canvas = document.querySelector("canvas");
    const docEl = document.documentElement;
    const scrollW = docEl ? docEl.scrollWidth : window.innerWidth;
    const scrollH = docEl ? docEl.scrollHeight : window.innerHeight;
    return {
      readyState: document.readyState,
      title: clean(document.title),
      scene: sceneName,
      booted,
      fonts,
      fontChecks: {
        GameFont: checkFont("GameFont"),
        rmmzMainFont: checkFont("rmmz-mainfont"),
        rmmzNumberFont: checkFont("rmmz-numberfont"),
      },
      glyphFallback: "unverified",
      viewport: {
        innerWidth: window.innerWidth,
        innerHeight: window.innerHeight,
        devicePixelRatio: window.devicePixelRatio || 1,
        canvasWidth: canvas ? canvas.width : null,
        canvasHeight: canvas ? canvas.height : null,
        scrollWidth: scrollW,
        scrollHeight: scrollH,
        overflowX: scrollW > window.innerWidth,
        overflowY: scrollH > window.innerHeight,
      },
      runtimeErrors: state.runtimeErrors.slice(),
    };
  };
  patchErrorHooks();
  window.__ATT_NW_OBSERVER__ = { snapshot };
  return snapshot();
})()"""


class CliError(Exception):
    """Structured CLI error mapped to an explicit exit code."""

    def __init__(
        self,
        exit_code: int,
        code: str,
        message: str,
        *,
        details: JsonDict | None = None,
    ) -> None:
        super().__init__(message)
        self.exit_code = exit_code
        self.code = code
        self.message = message
        self.details = details


class _JsonAwareArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:
        raise CliError(EXIT_VALIDATION, "cli_validation_error", message)


@dataclass(frozen=True, slots=True)
class GameRuntimeLayout:
    game_root: Path
    content_root: Path
    flavor: EngineFlavor
    main_html_path: Path
    executable_path: Path
    package_json_paths: tuple[Path, ...]


@dataclass(frozen=True, slots=True)
class CdpTarget:
    target_id: str
    target_type: str
    title: str
    url: str
    websocket_url: str


def _reject_json_constant(constant: str) -> NoReturn:
    raise ValueError(f"Non-standard JSON constant `{constant}` is forbidden")


def _parse_json_bytes(raw: bytes, *, context: str) -> Any:
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError as err:
        raise CliError(EXIT_VALIDATION, "invalid_utf8", f"`{context}` is not valid UTF-8: {err}") from err
    try:
        return json.loads(text, parse_constant=_reject_json_constant)
    except ValueError as err:
        raise CliError(EXIT_VALIDATION, "invalid_json", f"`{context}` is not valid JSON: {err}") from err


def _as_json_dict(value: Any) -> JsonDict | None:
    if isinstance(value, dict):
        return cast(JsonDict, value)
    return None


def _as_json_list(value: Any) -> list[Any] | None:
    if isinstance(value, list):
        return cast(list[Any], value)
    return None


def _ensure_within(path: Path, root: Path, *, label: str) -> Path:
    resolved_root = root.resolve(strict=True)
    resolved_path = path.resolve(strict=False)
    if not resolved_path.is_relative_to(resolved_root):
        raise CliError(
            EXIT_VALIDATION,
            "path_escapes_root",
            f"{label} escapes game root `{resolved_root}`: {resolved_path}",
        )
    return resolved_path


def _resolve_executable(game_root: Path, explicit_exe: Path | None) -> Path:
    if explicit_exe is not None:
        resolved = explicit_exe.resolve(strict=False)
        if not resolved.is_file():
            raise CliError(EXIT_VALIDATION, "exe_not_found", f"`--exe` file does not exist: {explicit_exe}")
        return resolved

    exes: list[Path] = []
    for entry in sorted(game_root.iterdir(), key=lambda p: p.name.casefold()):
        if entry.is_file() and entry.suffix.casefold() == ".exe":
            if entry.name.casefold() == "game.exe":
                return entry.resolve(strict=True)
            if entry.name.casefold() not in _IGNORED_EXES:
                exes.append(entry.resolve(strict=True))

    if len(exes) == 1:
        return exes[0]
    if not exes:
        raise CliError(
            EXIT_VALIDATION,
            "exe_not_found",
            f"No NW.js executable (Game.exe) found in `{game_root}`; specify `--exe`",
        )
    raise CliError(
        EXIT_VALIDATION,
        "ambiguous_exe",
        f"Multiple executables found in `{game_root}` without `Game.exe`; specify `--exe`",
    )


def discover_runtime_layout(game_dir: Path, *, explicit_exe: Path | None = None) -> GameRuntimeLayout:
    if not game_dir.exists() or not game_dir.is_dir():
        raise CliError(
            EXIT_VALIDATION,
            "invalid_game_dir",
            f"`--game-dir` is not an existing directory: {game_dir}",
        )

    game_root = game_dir.resolve(strict=True)
    www_system = game_root / "www" / "data" / "System.json"
    root_system = game_root / "data" / "System.json"

    if www_system.is_file():
        _ensure_within(www_system, game_root, label="www/data/System.json")
        content_root = (game_root / "www").resolve(strict=True)
        flavor: EngineFlavor = "mv"
    elif root_system.is_file():
        _ensure_within(root_system, game_root, label="data/System.json")
        content_root = game_root
        system_obj = _as_json_dict(_parse_json_bytes(root_system.read_bytes(), context=str(root_system)))
        if system_obj is None:
            raise CliError(EXIT_VALIDATION, "invalid_system_json", f"`{root_system}` must be a JSON object")
        advanced = _as_json_dict(system_obj.get("advanced"))
        is_mz = (content_root / "js" / "rmmz_core.js").is_file() or (
            advanced is not None and "mainFontFilename" in advanced
        )
        flavor = "mz" if is_mz else "mv"
    else:
        raise CliError(
            EXIT_VALIDATION,
            "not_rpg_maker_game",
            f"Neither `www/data/System.json` nor `data/System.json` exists under `{game_dir}`",
        )

    pkg_candidates: list[Path] = []
    for candidate in (game_root / "package.json", content_root / "package.json"):
        if candidate.is_file() and candidate.resolve(strict=True) not in pkg_candidates:
            pkg_candidates.append(_ensure_within(candidate, game_root, label="package.json"))

    main_html: Path | None = None
    for pkg_path in pkg_candidates:
        pkg_data = _as_json_dict(_parse_json_bytes(pkg_path.read_bytes(), context=str(pkg_path)))
        if pkg_data is None:
            raise CliError(EXIT_VALIDATION, "invalid_package_json", f"`{pkg_path}` must be a JSON object")
        main_raw = pkg_data.get("main")
        if isinstance(main_raw, str) and main_raw.strip():
            parsed = urlsplit(main_raw.strip())
            if parsed.scheme or parsed.netloc:
                raise CliError(
                    EXIT_VALIDATION,
                    "invalid_package_main",
                    f"`{pkg_path}` main entry cannot be a remote URL: {main_raw}",
                )
            candidate_html = pkg_path.parent / Path(unquote(parsed.path))
            resolved_html = _ensure_within(candidate_html, game_root, label="package.json main")
            if resolved_html.is_file():
                main_html = resolved_html
                break

    if main_html is None:
        fallback = content_root / "index.html"
        if fallback.is_file():
            main_html = _ensure_within(fallback, game_root, label="index.html")
        else:
            raise CliError(
                EXIT_VALIDATION,
                "main_html_not_found",
                f"Could not locate entry HTML from `package.json` or `{fallback}`",
            )

    exe_path = _resolve_executable(game_root, explicit_exe)
    return GameRuntimeLayout(
        game_root=game_root,
        content_root=content_root,
        flavor=flavor,
        main_html_path=main_html,
        executable_path=exe_path,
        package_json_paths=tuple(pkg_candidates),
    )


def _copy_or_link_tree(src_root: Path, dst_root: Path, *, skip_dirs: set[Path]) -> None:
    dst_root.mkdir(parents=True, exist_ok=True)
    for item in src_root.iterdir():
        resolved_item = item.resolve(strict=False)
        if item.is_dir() and not item.is_symlink():
            if resolved_item in skip_dirs:
                continue
            _copy_or_link_tree(item, dst_root / item.name, skip_dirs=skip_dirs)
            continue
        if item.is_file():
            dst_file = dst_root / item.name
            if item.name.casefold() == "package.json":
                shutil.copy2(item, dst_file)
                continue
            try:
                dst_file.hardlink_to(item)
            except OSError:
                shutil.copy2(item, dst_file)


def _strip_disable_devtools_in_temp(pkg_path: Path) -> bool:
    if not pkg_path.is_file():
        return False
    raw = pkg_path.read_bytes()
    pkg_obj = _as_json_dict(_parse_json_bytes(raw, context=str(pkg_path)))
    if pkg_obj is None:
        return False
    chromium_args = pkg_obj.get("chromium-args")
    if not isinstance(chromium_args, str) or "--disable-devtools" not in chromium_args:
        return False
    cleaned = _CHROME_DEVTOOLS_FLAG_RE.sub("", chromium_args).strip()
    pkg_obj["chromium-args"] = cleaned
    pkg_path.write_text(json.dumps(pkg_obj, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return True


def prepare_isolated_workspace(
    layout: GameRuntimeLayout,
    *,
    temp_root: Path,
    in_place: bool,
) -> tuple[Path, Path, Path, Path, bool]:
    """Return (effective_game_root, effective_entry, effective_exe, profile_dir, stripped_devtools)."""

    profile_dir = temp_root / "_nw_profile"
    profile_dir.mkdir(parents=True, exist_ok=True)

    if in_place:
        return (
            layout.game_root,
            layout.main_html_path,
            layout.executable_path,
            profile_dir,
            False,
        )

    copied_game_root = temp_root / layout.game_root.name
    skip_dirs: set[Path] = {
        (layout.game_root / "save").resolve(strict=False),
        (layout.content_root / "save").resolve(strict=False),
    }
    _copy_or_link_tree(layout.game_root, copied_game_root, skip_dirs=skip_dirs)

    stripped = False
    for orig_pkg in layout.package_json_paths:
        rel_pkg = orig_pkg.relative_to(layout.game_root)
        if _strip_disable_devtools_in_temp(copied_game_root / rel_pkg):
            stripped = True

    rel_entry = layout.main_html_path.relative_to(layout.game_root)
    effective_entry = (copied_game_root / rel_entry).resolve(strict=True)

    if layout.executable_path.is_relative_to(layout.game_root):
        rel_exe = layout.executable_path.relative_to(layout.game_root)
        effective_exe = (copied_game_root / rel_exe).resolve(strict=True)
    else:
        effective_exe = layout.executable_path

    return copied_game_root, effective_entry, effective_exe, profile_dir, stripped


def normalized_file_target_path(url: str) -> Path | None:
    parsed = urlsplit(url)
    if parsed.scheme.casefold() != "file" or parsed.hostname not in {None, "", "localhost"}:
        return None
    raw_path = unquote(parsed.path)
    if re.match(r"^/[A-Za-z]:/", raw_path):
        raw_path = raw_path[1:]
    if not raw_path:
        return None
    return Path(raw_path).resolve(strict=False)


def match_cdp_target(
    targets: Sequence[CdpTarget],
    *,
    expected_game_root: Path,
    expected_entry: Path,
) -> CdpTarget | None:
    resolved_root = expected_game_root.resolve(strict=True)
    resolved_entry = expected_entry.resolve(strict=True)
    rel_entry_posix = resolved_entry.relative_to(resolved_root).as_posix()
    entry_name_posix = resolved_entry.name

    matches: list[CdpTarget] = []
    for target in targets:
        if target.target_type not in {"page", "webview"}:
            continue
        parsed = urlsplit(target.url)
        scheme = parsed.scheme.casefold()
        if scheme == "file":
            file_path = normalized_file_target_path(target.url)
            if file_path is None:
                continue
            if not file_path.is_relative_to(resolved_root):
                continue
            if file_path == resolved_entry:
                matches.append(target)
        elif scheme == "chrome-extension":
            ext_rel = unquote(parsed.path).lstrip("/")
            if not ext_rel or ext_rel == "_generated_background_page.html":
                continue
            if ext_rel == rel_entry_posix or (
                rel_entry_posix.startswith("www/") and ext_rel == entry_name_posix
            ):
                matches.append(target)
    if len(matches) == 1:
        return matches[0]
    if len(matches) > 1:
        raise CliError(
            EXIT_FATAL,
            "cdp_ambiguous_target",
            "NW.js exposed multiple CDP targets matching the game entry HTML",
        )
    return None


def reserve_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _win32_loopback_listener_pids(port: int) -> frozenset[int]:
    if sys.platform != "win32":
        return frozenset()

    class _MibTcpRowOwnerPid(ctypes.Structure):
        _fields_ = (
            ("state", wintypes.DWORD),
            ("local_address", wintypes.DWORD),
            ("local_port", wintypes.DWORD),
            ("remote_address", wintypes.DWORD),
            ("remote_port", wintypes.DWORD),
            ("owning_pid", wintypes.DWORD),
        )

    iphlpapi = ctypes.WinDLL("iphlpapi.dll", use_last_error=True)
    get_table = iphlpapi.GetExtendedTcpTable
    get_table.argtypes = (
        ctypes.c_void_p,
        ctypes.POINTER(wintypes.DWORD),
        wintypes.BOOL,
        wintypes.ULONG,
        wintypes.DWORD,
        wintypes.ULONG,
    )
    get_table.restype = wintypes.DWORD

    size = wintypes.DWORD(0)
    af_inet = 2
    tcp_table_owner_pid_listener = 3
    err_insufficient_buffer = 122

    res = int(get_table(None, ctypes.byref(size), False, af_inet, tcp_table_owner_pid_listener, 0))
    if res not in {0, err_insufficient_buffer} or size.value < 4:
        return frozenset()

    buf = ctypes.create_string_buffer(size.value)
    res = int(get_table(buf, ctypes.byref(size), False, af_inet, tcp_table_owner_pid_listener, 0))
    if res != 0:
        return frozenset()

    num_entries = int(struct.unpack_from("<I", buf.raw, 0)[0])
    row_size = ctypes.sizeof(_MibTcpRowOwnerPid)
    loopback_addr = int.from_bytes(socket.inet_aton("127.0.0.1"), "little")
    pids: set[int] = set()
    for idx in range(num_entries):
        offset = 4 + idx * row_size
        if offset + row_size > len(buf.raw):
            break
        row = _MibTcpRowOwnerPid.from_buffer_copy(buf.raw, offset)
        actual_port = socket.ntohs(int(row.local_port) & 0xFFFF)
        if int(row.local_address) == loopback_addr and actual_port == port:
            pids.add(int(row.owning_pid))
    return frozenset(pids)


def _win32_process_tree_pids(root_pid: int) -> frozenset[int]:
    if sys.platform != "win32":
        return frozenset({root_pid})

    class _ProcessEntry32W(ctypes.Structure):
        _fields_ = (
            ("size", wintypes.DWORD),
            ("usage", wintypes.DWORD),
            ("process_id", wintypes.DWORD),
            ("default_heap_id", ctypes.c_size_t),
            ("module_id", wintypes.DWORD),
            ("thread_count", wintypes.DWORD),
            ("parent_process_id", wintypes.DWORD),
            ("base_priority", wintypes.LONG),
            ("flags", wintypes.DWORD),
            ("executable", wintypes.WCHAR * 260),
        )

    kernel32 = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    snap = kernel32.CreateToolhelp32Snapshot(0x2, 0)
    invalid_handle = wintypes.HANDLE(-1).value
    if snap == invalid_handle:
        return frozenset({root_pid})

    children: dict[int, list[int]] = {}
    try:
        entry = _ProcessEntry32W()
        entry.size = ctypes.sizeof(_ProcessEntry32W)
        ok = bool(kernel32.Process32FirstW(snap, ctypes.byref(entry)))
        while ok:
            children.setdefault(int(entry.parent_process_id), []).append(int(entry.process_id))
            ok = bool(kernel32.Process32NextW(snap, ctypes.byref(entry)))
    finally:
        kernel32.CloseHandle(snap)

    tree: set[int] = {root_pid}
    stack = [root_pid]
    while stack:
        current = stack.pop()
        for child in children.get(current, ()):
            if child not in tree:
                tree.add(child)
                stack.append(child)
    return frozenset(tree)


def _terminate_pid_tree(root_pid: int) -> None:
    if sys.platform != "win32":
        return
    pids = _win32_process_tree_pids(root_pid)
    kernel32 = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    process_terminate = 0x0001
    for pid in sorted(pids, reverse=True):
        handle = kernel32.OpenProcess(process_terminate, False, pid)
        if handle:
            try:
                kernel32.TerminateProcess(handle, 1)
            finally:
                kernel32.CloseHandle(handle)


def _read_cdp_targets(port: int) -> list[CdpTarget]:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(f"http://127.0.0.1:{port}/json/list", method="GET")
    try:
        with opener.open(req, timeout=2.0) as resp:
            raw = resp.read()
    except (OSError, urllib.error.URLError) as err:
        raise CliError(EXIT_FATAL, "cdp_http_unavailable", f"CDP /json/list unreachable: {err}") from err

    payload = _as_json_list(_parse_json_bytes(raw, context=f"http://127.0.0.1:{port}/json/list"))
    if payload is None:
        raise CliError(EXIT_FATAL, "cdp_protocol_error", "CDP /json/list did not return a JSON array")

    targets: list[CdpTarget] = []
    for raw_item in payload:
        item = _as_json_dict(raw_item)
        if item is None:
            continue
        ws_url = item.get("webSocketDebuggerUrl")
        page_url = item.get("url")
        t_type = item.get("type")
        if not isinstance(ws_url, str) or not isinstance(page_url, str) or not isinstance(t_type, str):
            continue
        parsed_ws = urlsplit(ws_url)
        if parsed_ws.scheme.casefold() != "ws" or parsed_ws.hostname != "127.0.0.1" or parsed_ws.port != port:
            continue
        targets.append(
            CdpTarget(
                target_id=str(item.get("id", "")),
                target_type=t_type,
                title=str(item.get("title", "")),
                url=page_url,
                websocket_url=ws_url,
            )
        )
    return targets


class CdpConnection:
    """Minimal zero-dependency RFC 6455 loopback WebSocket client for CDP."""

    def __init__(self, websocket_url: str, *, timeout: float = 5.0) -> None:
        parsed = urlsplit(websocket_url)
        if parsed.scheme.casefold() != "ws" or parsed.hostname != "127.0.0.1" or parsed.port is None:
            raise CliError(
                EXIT_FATAL,
                "cdp_protocol_error",
                f"Non-loopback CDP WebSocket URL: {websocket_url}",
            )
        host = parsed.hostname
        port = parsed.port
        resource = parsed.path or "/"
        if parsed.query:
            resource = f"{resource}?{parsed.query}"

        sock = socket.create_connection((host, port), timeout=timeout)
        sock.settimeout(min(timeout, _RECV_SLICE_SECONDS))
        self._sock = sock
        self._default_timeout = timeout
        self._buffer = bytearray()
        self._next_id = 1
        self.events: list[JsonDict] = []

        key = base64.b64encode(secrets.token_bytes(16)).decode("ascii")
        digest = hashlib.sha1((key + _WS_GUID).encode("ascii")).digest()
        expected_accept = base64.b64encode(digest).decode("ascii")
        handshake = (
            f"GET {resource} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            f"Upgrade: websocket\r\n"
            f"Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n\r\n"
        ).encode("ascii")
        self._sock.sendall(handshake)

        handshake_deadline = time.monotonic() + timeout
        header_bytes = self._read_until(
            b"\r\n\r\n",
            deadline=handshake_deadline,
            timeout_message="Timed out waiting for CDP WebSocket handshake",
        )
        header_text = header_bytes.decode("latin-1")
        lines = header_text.split("\r\n")
        if not lines or "101" not in lines[0]:
            self.close()
            raise CliError(
                EXIT_FATAL,
                "cdp_ws_handshake_failed",
                f"Unexpected WebSocket status: {lines[0]!r}",
            )
        headers: dict[str, str] = {}
        for line in lines[1:]:
            if ":" in line:
                k, v = line.split(":", 1)
                headers[k.strip().casefold()] = v.strip()
        if headers.get("sec-websocket-accept") != expected_accept:
            self.close()
            raise CliError(EXIT_FATAL, "cdp_ws_handshake_failed", "Invalid Sec-WebSocket-Accept header")

    def _recv_chunk(
        self,
        size: int,
        *,
        deadline: float,
        timeout_message: str,
        closed_message: str,
    ) -> bytes:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise CliError(EXIT_FATAL, "cdp_timeout", timeout_message)
            self._sock.settimeout(min(remaining, _RECV_SLICE_SECONDS))
            try:
                chunk = self._sock.recv(size)
            except TimeoutError:
                continue
            if not chunk:
                raise CliError(EXIT_FATAL, "cdp_ws_closed", closed_message)
            return chunk

    def _read_exact(
        self,
        n: int,
        *,
        deadline: float | None = None,
        timeout_message: str = "Timed out waiting for CDP WebSocket frame",
    ) -> bytes:
        effective_deadline = time.monotonic() + self._default_timeout if deadline is None else deadline
        while len(self._buffer) < n:
            chunk = self._recv_chunk(
                max(4096, n - len(self._buffer)),
                deadline=effective_deadline,
                timeout_message=timeout_message,
                closed_message="CDP WebSocket closed unexpectedly",
            )
            self._buffer.extend(chunk)
        out = bytes(self._buffer[:n])
        del self._buffer[:n]
        return out

    def _read_until(
        self,
        marker: bytes,
        *,
        deadline: float | None = None,
        timeout_message: str = "Timed out waiting for CDP WebSocket handshake",
    ) -> bytes:
        effective_deadline = time.monotonic() + self._default_timeout if deadline is None else deadline
        while True:
            idx = self._buffer.find(marker)
            if idx != -1:
                end = idx + len(marker)
                out = bytes(self._buffer[:end])
                del self._buffer[:end]
                return out
            chunk = self._recv_chunk(
                4096,
                deadline=effective_deadline,
                timeout_message=timeout_message,
                closed_message="CDP WebSocket closed during handshake",
            )
            self._buffer.extend(chunk)

    def _send_frame(self, opcode: int, payload: bytes) -> None:
        mask = secrets.token_bytes(4)
        length = len(payload)
        header = bytearray([0x80 | (opcode & 0x0F)])
        if length < 126:
            header.append(0x80 | length)
        elif length <= 0xFFFF:
            header.append(0x80 | 126)
            header.extend(struct.pack(">H", length))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack(">Q", length))
        header.extend(mask)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self._sock.sendall(bytes(header) + masked)

    def _recv_message(
        self,
        *,
        deadline: float | None = None,
        timeout_message: str = "Timed out waiting for CDP WebSocket message",
    ) -> tuple[int, bytes]:
        effective_deadline = time.monotonic() + self._default_timeout if deadline is None else deadline
        msg_opcode: int | None = None
        fragments: list[bytes] = []
        while True:
            b1, b2 = self._read_exact(2, deadline=effective_deadline, timeout_message=timeout_message)
            fin = bool(b1 & 0x80)
            opcode = b1 & 0x0F
            masked = bool(b2 & 0x80)
            length = b2 & 0x7F
            if length == 126:
                length = int(
                    struct.unpack(
                        ">H",
                        self._read_exact(2, deadline=effective_deadline, timeout_message=timeout_message),
                    )[0]
                )
            elif length == 127:
                length = int(
                    struct.unpack(
                        ">Q",
                        self._read_exact(8, deadline=effective_deadline, timeout_message=timeout_message),
                    )[0]
                )
            mask_key = (
                self._read_exact(4, deadline=effective_deadline, timeout_message=timeout_message)
                if masked
                else b""
            )
            payload = self._read_exact(length, deadline=effective_deadline, timeout_message=timeout_message)
            if masked:
                payload = bytes(b ^ mask_key[i % 4] for i, b in enumerate(payload))

            if opcode == 0x9:  # ping -> pong
                self._send_frame(0xA, payload)
                continue
            if opcode == 0xA:  # pong
                continue
            if opcode == 0x8:  # close
                return 0x8, payload

            if opcode != 0x0:
                msg_opcode = opcode
            fragments.append(payload)
            if fin:
                return (msg_opcode if msg_opcode is not None else 0x1), b"".join(fragments)

    def call(self, method: str, params: JsonDict | None = None, *, timeout: float = 10.0) -> JsonDict:
        req_id = self._next_id
        self._next_id += 1
        body = json.dumps({"id": req_id, "method": method, "params": params or {}}, ensure_ascii=False)
        self._sock.settimeout(timeout)
        self._send_frame(0x1, body.encode("utf-8"))

        deadline = time.monotonic() + timeout
        timeout_msg = f"Timed out waiting for CDP response to `{method}`"
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise CliError(EXIT_FATAL, "cdp_timeout", timeout_msg)
            opcode, raw = self._recv_message(deadline=deadline, timeout_message=timeout_msg)
            if opcode == 0x8:
                raise CliError(EXIT_FATAL, "cdp_ws_closed", f"CDP closed while awaiting `{method}`")
            if opcode != 0x1:
                continue
            msg = _as_json_dict(_parse_json_bytes(raw, context=f"cdp:{method}"))
            if msg is None:
                continue
            if msg.get("id") == req_id:
                if "error" in msg and msg["error"] is not None:
                    raise CliError(EXIT_FATAL, "cdp_method_error", f"CDP `{method}` failed: {msg['error']}")
                result = _as_json_dict(msg.get("result"))
                return result if result is not None else {}
            self.events.append(msg)

    def evaluate(self, expression: str, *, await_promise: bool = False, timeout: float = 10.0) -> Any:
        result = self.call(
            "Runtime.evaluate",
            {
                "expression": expression,
                "returnByValue": True,
                "awaitPromise": await_promise,
            },
            timeout=timeout,
        )
        if "exceptionDetails" in result and result["exceptionDetails"] is not None:
            raise CliError(
                EXIT_FATAL,
                "cdp_eval_exception",
                f"Runtime.evaluate threw exception: {result['exceptionDetails']}",
            )
        remote = _as_json_dict(result.get("result"))
        if remote is not None:
            return remote.get("value")
        return None

    def close(self) -> None:
        with contextlib.suppress(OSError):
            self._send_frame(0x8, b"")
        with contextlib.suppress(OSError):
            self._sock.close()


def _paeth_predictor(left: int, above: int, upper_left: int) -> int:
    est = left + above - upper_left
    dl = abs(est - left)
    da = abs(est - above)
    du = abs(est - upper_left)
    if dl <= da and dl <= du:
        return left
    if da <= du:
        return above
    return upper_left


def _reconstruct_scanline(
    filtered: bytes,
    previous: bytearray | None,
    filter_type: int,
    bpp: int,
) -> bytearray:
    out = bytearray(len(filtered))
    for i, val in enumerate(filtered):
        left = out[i - bpp] if i >= bpp else 0
        above = previous[i] if previous is not None else 0
        upper_left = previous[i - bpp] if previous is not None and i >= bpp else 0
        if filter_type == 0:
            pred = 0
        elif filter_type == 1:
            pred = left
        elif filter_type == 2:
            pred = above
        elif filter_type == 3:
            pred = (left + above) // 2
        elif filter_type == 4:
            pred = _paeth_predictor(left, above, upper_left)
        else:
            raise CliError(EXIT_FATAL, "invalid_png", f"Invalid PNG scanline filter type: {filter_type}")
        out[i] = (val + pred) & 0xFF
    return out


def _iter_idat_ranges(data: bytes) -> Iterator[tuple[int, int]]:
    offset = len(_PNG_SIGNATURE)
    while offset < len(data):
        length = int(struct.unpack_from(">I", data, offset)[0])
        chunk_type = data[offset + 4 : offset + 8]
        start = offset + 8
        end = start + length
        if chunk_type == b"IDAT":
            yield start, end
        offset = end + 4
        if chunk_type == b"IEND":
            return


def validate_png_bytes(data: bytes, *, min_width: int = 64, min_height: int = 64) -> tuple[int, int]:
    """Verify PNG signature, chunk CRCs, zlib scanlines, and minimum dimensions."""

    if not data.startswith(_PNG_SIGNATURE):
        raise CliError(EXIT_FATAL, "invalid_png", "Screenshot data lacks PNG signature")
    view = memoryview(data)
    offset = len(_PNG_SIGNATURE)
    width: int | None = None
    height: int | None = None
    bit_depth: int | None = None
    color_type: int | None = None
    bpp: int | None = None
    saw_idat = False
    saw_iend = False

    while offset < len(data):
        if offset + 12 > len(data):
            raise CliError(EXIT_FATAL, "invalid_png", "Truncated PNG chunk header")
        length = int(struct.unpack_from(">I", data, offset)[0])
        chunk_type = data[offset + 4 : offset + 8]
        chunk_end = offset + 12 + length
        if chunk_end > len(data):
            raise CliError(EXIT_FATAL, "invalid_png", "PNG chunk extends past EOF")
        payload = view[offset + 8 : offset + 8 + length]
        expected_crc = int(struct.unpack_from(">I", data, offset + 8 + length)[0])
        actual_crc = binascii.crc32(payload, binascii.crc32(chunk_type)) & 0xFFFFFFFF
        if expected_crc != actual_crc:
            raise CliError(EXIT_FATAL, "invalid_png", f"Invalid PNG CRC in chunk {chunk_type!r}")
        if width is None:
            if chunk_type != b"IHDR" or length != 13:
                raise CliError(EXIT_FATAL, "invalid_png", "First PNG chunk must be 13-byte IHDR")
            width, height, bit_depth, color_type, comp, flt, interlace = struct.unpack(">IIBBBBB", payload)
            if width == 0 or height == 0 or comp != 0 or flt != 0 or interlace != 0:
                raise CliError(EXIT_FATAL, "invalid_png", "Unsupported or zero-sized PNG IHDR")
            bpp = _PNG_BITS_PER_PIXEL.get((color_type, bit_depth))
            if bpp is None:
                raise CliError(EXIT_FATAL, "invalid_png", "Unsupported PNG color_type / bit_depth")
        elif chunk_type == b"IDAT":
            saw_idat = True
        elif chunk_type == b"IEND":
            saw_iend = True
            offset = chunk_end
            break
        offset = chunk_end

    if not saw_iend or not saw_idat or width is None or height is None or bpp is None or offset != len(data):
        raise CliError(EXIT_FATAL, "invalid_png", "Incomplete PNG structure")
    if width < min_width or height < min_height:
        raise CliError(
            EXIT_FATAL,
            "screenshot_too_small",
            f"Captured screenshot {width}x{height} is smaller than {min_width}x{min_height}",
        )

    row_bytes = (width * bpp + 7) // 8
    row_size = row_bytes + 1
    filter_bpp = max(1, (bpp + 7) // 8)
    decoder = zlib.decompressobj()
    row = bytearray()
    row_count = 0
    previous: bytearray | None = None

    try:
        for start, end in _iter_idat_ranges(data):
            chunk = bytes(view[start:end])
            decompressed = decoder.decompress(chunk)
            mv = memoryview(decompressed)
            pos = 0
            while pos < len(mv):
                need = row_size - len(row)
                take = mv[pos : pos + need]
                row.extend(take)
                pos += len(take)
                if len(row) == row_size:
                    if row_count >= height:
                        raise CliError(EXIT_FATAL, "invalid_png", "PNG has extra scanlines")
                    previous = _reconstruct_scanline(bytes(row[1:]), previous, row[0], filter_bpp)
                    row.clear()
                    row_count += 1
        tail = decoder.flush()
        if tail:
            row.extend(tail)
            if len(row) == row_size and row_count < height:
                previous = _reconstruct_scanline(bytes(row[1:]), previous, row[0], filter_bpp)
                row.clear()
                row_count += 1
    except zlib.error as err:
        raise CliError(EXIT_FATAL, "invalid_png", f"PNG IDAT zlib decompression failed: {err}") from err

    if not decoder.eof or row or row_count != height:
        raise CliError(EXIT_FATAL, "invalid_png", "PNG scanline count mismatch")
    return width, height


def _collect_cdp_errors(events: list[JsonDict]) -> tuple[list[JsonDict], list[JsonDict]]:
    runtime_errors: list[JsonDict] = []
    console_errors: list[JsonDict] = []
    for ev in events:
        method = ev.get("method")
        params = _as_json_dict(ev.get("params"))
        if params is None:
            continue
        if method == "Runtime.exceptionThrown":
            details = _as_json_dict(params.get("exceptionDetails"))
            msg = "Runtime exception"
            if details is not None:
                text = str(details.get("text") or "Runtime exception")
                exc_obj = _as_json_dict(details.get("exception"))
                desc = exc_obj.get("description") if exc_obj is not None else None
                url = details.get("url")
                msg = f"{text}: {desc}" if isinstance(desc, str) and desc else text
                if isinstance(url, str) and url:
                    msg = f"{msg} ({url})"
            runtime_errors.append({"source": "Runtime.exceptionThrown", "message": msg})
        elif method == "Runtime.consoleAPICalled":
            if params.get("type") == "error":
                args = _as_json_list(params.get("args"))
                text_parts: list[str] = []
                if args is not None:
                    for raw_item in args:
                        item = _as_json_dict(raw_item)
                        if item is not None:
                            text_parts.append(str(item.get("value") or item.get("description") or ""))
                console_errors.append({"source": "console.error", "message": " ".join(text_parts).strip()})
        elif method == "Log.entryAdded":
            entry = _as_json_dict(params.get("entry"))
            if entry is not None and entry.get("level") == "error":
                console_errors.append({"source": "Log.entryAdded", "message": str(entry.get("text", ""))})
    return runtime_errors, console_errors


def _cleanup_dir(path: Path) -> None:
    if not path.exists():
        return
    for _ in range(10):
        try:
            shutil.rmtree(path)
            return
        except OSError:
            time.sleep(0.2)
    shutil.rmtree(path, ignore_errors=True)


def _atomic_write_bytes(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="wb",
            dir=path.parent,
            prefix=f".{path.name}.",
            suffix=".tmp",
            delete=False,
        ) as handle:
            tmp_path = Path(handle.name)
            handle.write(data)
        tmp_path.replace(path)
    except BaseException:
        if tmp_path is not None:
            with contextlib.suppress(OSError):
                tmp_path.unlink(missing_ok=True)
        raise


def run_cdp_inspection(
    *,
    port: int,
    expected_game_root: Path,
    expected_entry: Path,
    timeout: float,
    screenshot_path: Path | None,
    root_pid: int | None = None,
    verify_pid_ownership: bool = False,
    poll_process: Callable[[], int | None] | None = None,
) -> tuple[JsonDict, int]:
    """Attach to loopback CDP endpoint, wait for boot completion, and inspect state."""

    deadline = time.monotonic() + timeout
    target: CdpTarget | None = None
    saw_port_bound = False

    while time.monotonic() < deadline:
        if verify_pid_ownership and root_pid is not None and sys.platform == "win32":
            listeners = _win32_loopback_listener_pids(port)
            tree = _win32_process_tree_pids(root_pid)
            if not (listeners & tree):
                if poll_process is not None and (rc := poll_process()) is not None:
                    raise CliError(
                        EXIT_FATAL,
                        "process_exited_early",
                        f"NW.js process exited prematurely (exit code {rc}) "
                        f"before exposing CDP on 127.0.0.1:{port}",
                        details={"returncode": rc, "port": port},
                    )
                time.sleep(0.15)
                continue
            saw_port_bound = True
        try:
            targets = _read_cdp_targets(port)
            saw_port_bound = True
            target = match_cdp_target(
                targets,
                expected_game_root=expected_game_root,
                expected_entry=expected_entry,
            )
            if target is not None:
                break
        except CliError as err:
            if err.code != "cdp_http_unavailable":
                raise
        if poll_process is not None and (rc := poll_process()) is not None:
            raise CliError(
                EXIT_FATAL,
                "process_exited_early",
                f"NW.js process exited prematurely (exit code {rc}) before exposing CDP on 127.0.0.1:{port}",
                details={"returncode": rc, "port": port},
            )
        time.sleep(0.2)

    if target is None:
        process_alive = poll_process() is None if poll_process is not None else None
        timeout_details: JsonDict = {
            "port": port,
            "port_bound": saw_port_bound,
            "process_alive": process_alive,
        }
        timeout_msg = (
            f"Timed out after {timeout:.1f}s waiting for NW.js CDP target matching `{expected_entry}`"
        )
        if process_alive is True and not saw_port_bound:
            timeout_msg += (
                " (executable stayed alive without opening `--remote-debugging-port`; "
                "runtime may be a non-SDK NW.js build)"
            )
        raise CliError(EXIT_FATAL, "cdp_target_timeout", timeout_msg, details=timeout_details)

    conn = CdpConnection(target.websocket_url, timeout=min(10.0, timeout))
    try:
        conn.call("Runtime.enable")
        conn.call("Log.enable")
        conn.call("Page.enable")

        snapshot: JsonDict | None = None
        while time.monotonic() < deadline:
            raw_snap = _as_json_dict(
                conn.evaluate(_OBSERVER_JS, timeout=min(10.0, max(1.0, deadline - time.monotonic())))
            )
            if raw_snap is not None:
                snapshot = raw_snap
                runtime_errs = _as_json_list(snapshot.get("runtimeErrors"))
                if snapshot.get("booted") is True or (runtime_errs is not None and len(runtime_errs) > 0):
                    break
            if poll_process is not None and (rc := poll_process()) is not None:
                raise CliError(
                    EXIT_FATAL,
                    "process_exited_early",
                    f"NW.js process exited prematurely (exit code {rc}) before completing Scene_Boot",
                    details={"returncode": rc, "port": port},
                )
            time.sleep(0.25)

        if snapshot is None:
            snapshot = {}

        cdp_runtime_errs, cdp_console_errs = _collect_cdp_errors(conn.events)
        page_runtime_errs = _as_json_list(snapshot.get("runtimeErrors"))
        combined_runtime_errs: list[JsonDict] = []
        if page_runtime_errs is not None:
            for raw_err_item in page_runtime_errs:
                err_item = _as_json_dict(raw_err_item)
                if err_item is not None:
                    combined_runtime_errs.append(err_item)
        combined_runtime_errs.extend(cdp_runtime_errs)

        screenshot_info: JsonDict | None = None
        if screenshot_path is not None:
            cap = conn.call("Page.captureScreenshot", {"format": "png", "fromSurface": True}, timeout=15.0)
            b64_data = cap.get("data")
            if not isinstance(b64_data, str) or not b64_data:
                raise CliError(
                    EXIT_FATAL,
                    "screenshot_failed",
                    "CDP Page.captureScreenshot returned empty data",
                )
            png_bytes = base64.b64decode(b64_data, validate=True)
            width, height = validate_png_bytes(png_bytes)
            _atomic_write_bytes(screenshot_path, png_bytes)
            screenshot_info = {
                "path": str(screenshot_path),
                "width": width,
                "height": height,
                "size_bytes": len(png_bytes),
            }

        with contextlib.suppress(CliError):
            conn.call("Browser.close", timeout=2.0)

        booted = bool(snapshot.get("booted"))
        has_errors = bool(combined_runtime_errs or cdp_console_errs)
        data: JsonDict = {
            "target_url": target.url,
            "target_title": target.title,
            "title": snapshot.get("title", target.title),
            "scene": snapshot.get("scene"),
            "booted": booted,
            "fonts": snapshot.get("fonts", []),
            "font_checks": snapshot.get("fontChecks", {}),
            "glyph_fallback": snapshot.get("glyphFallback", "unverified"),
            "viewport": snapshot.get("viewport", {}),
            "runtime_errors": combined_runtime_errs,
            "console_errors": cdp_console_errs,
            "screenshot": screenshot_info,
        }
        exit_code = EXIT_SUCCESS if (booted and not has_errors) else EXIT_FATAL
        return data, exit_code
    finally:
        conn.close()


def inspect_nwjs_runtime(
    *,
    game_dir: Path,
    exe_path: Path | None,
    timeout: float,
    screenshot_path: Path | None,
    in_place: bool,
    keep_temp: bool,
) -> tuple[JsonDict, int]:
    if not math.isfinite(timeout) or timeout <= 0.0:
        raise CliError(EXIT_VALIDATION, "invalid_timeout", "`--timeout` must be a positive finite number")
    if screenshot_path is not None and screenshot_path.exists() and screenshot_path.is_dir():
        raise CliError(
            EXIT_VALIDATION,
            "invalid_screenshot_path",
            f"`--screenshot` points to an existing directory: {screenshot_path}",
        )

    layout = discover_runtime_layout(game_dir, explicit_exe=exe_path)
    temp_root = Path(tempfile.mkdtemp(prefix="att-nwjs-"))
    proc: subprocess.Popen[bytes] | None = None
    graceful_close = False

    try:
        effective_root, effective_entry, effective_exe, profile_dir, stripped_devtools = (
            prepare_isolated_workspace(layout, temp_root=temp_root, in_place=in_place)
        )
        port = reserve_loopback_port()
        cmd = [
            str(effective_exe),
            "--remote-debugging-address=127.0.0.1",
            f"--remote-debugging-port={port}",
            f"--user-data-dir={profile_dir}",
        ]
        creationflags = subprocess.CREATE_NEW_PROCESS_GROUP if sys.platform == "win32" else 0
        proc = subprocess.Popen(
            cmd,
            cwd=str(effective_root),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=creationflags,
        )

        cdp_data, exit_code = run_cdp_inspection(
            port=port,
            expected_game_root=effective_root,
            expected_entry=effective_entry,
            timeout=timeout,
            screenshot_path=screenshot_path,
            root_pid=proc.pid,
            verify_pid_ownership=(sys.platform == "win32"),
            poll_process=proc.poll,
        )
        graceful_close = True
        cdp_data["flavor"] = layout.flavor
        cdp_data["in_place"] = in_place
        cdp_data["stripped_disable_devtools"] = stripped_devtools
        cdp_data["temp_dir"] = str(temp_root) if keep_temp else None
        return cdp_data, exit_code
    finally:
        is_main = threading.current_thread() is threading.main_thread()
        prev_sigint = signal.getsignal(signal.SIGINT) if is_main else None
        if is_main:
            signal.signal(signal.SIGINT, signal.SIG_IGN)
        try:
            if proc is not None:
                if graceful_close:
                    with contextlib.suppress(subprocess.TimeoutExpired):
                        proc.wait(timeout=2.5)
                if proc.poll() is None:
                    _terminate_pid_tree(proc.pid)
                    with contextlib.suppress(OSError):
                        proc.terminate()
                    try:
                        proc.wait(timeout=2.5)
                    except subprocess.TimeoutExpired:
                        with contextlib.suppress(OSError):
                            proc.kill()
                        with contextlib.suppress(subprocess.TimeoutExpired):
                            proc.wait(timeout=2.0)
            if not keep_temp:
                _cleanup_dir(temp_root)
        finally:
            if is_main and prev_sigint is not None:
                signal.signal(signal.SIGINT, prev_sigint)


def _emit_json(
    *,
    ok: bool,
    command: str,
    exit_code: int,
    data: JsonDict,
    warnings: list[str] | None = None,
    error: JsonDict | None = None,
) -> None:
    envelope: JsonDict = {
        "ok": ok,
        "command": command,
        "exit_code": exit_code,
        "data": data,
        "warnings": warnings or [],
        "error": error,
    }
    sys.stdout.write(json.dumps(envelope, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def _build_parser() -> _JsonAwareArgumentParser:
    parser = _JsonAwareArgumentParser(
        prog="inspect_nwjs_runtime.py",
        description="Stateless, isolated NW.js runtime inspector for RPG Maker MV/MZ.",
    )
    subparsers = parser.add_subparsers(dest="command", required=True, parser_class=_JsonAwareArgumentParser)

    inspect_p = subparsers.add_parser("inspect", help="Launch game in isolated copy and inspect via CDP")
    inspect_p.add_argument("--game-dir", required=True, help="Path to RPG Maker MV/MZ game directory")
    inspect_p.add_argument("--exe", default=None, help="Explicit NW.js executable path (default: Game.exe)")
    inspect_p.add_argument(
        "--timeout",
        type=float,
        default=75.0,
        help="Boot & inspection timeout in seconds (default: 75.0)",
    )
    inspect_p.add_argument("--screenshot", default=None, help="Optional PNG path to save viewport screenshot")
    inspect_p.add_argument(
        "--in-place",
        action="store_true",
        help="Run directly against --game-dir without temp isolation (profile still isolated)",
    )
    inspect_p.add_argument(
        "--keep-temp",
        action="store_true",
        help="Keep isolated temporary workspace after exit",
    )
    inspect_p.add_argument("--json", action="store_true", help="Emit machine-readable JSON to stdout")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    json_requested = "--json" in raw_argv

    def _handle_sigint(_signum: int, _frame: Any) -> NoReturn:
        raise KeyboardInterrupt

    is_main_thread = threading.current_thread() is threading.main_thread()
    previous_handler = signal.getsignal(signal.SIGINT) if is_main_thread else None
    if is_main_thread:
        signal.signal(signal.SIGINT, _handle_sigint)
    try:
        parser = _build_parser()
        args = parser.parse_args(raw_argv)

        data, exit_code = inspect_nwjs_runtime(
            game_dir=Path(args.game_dir),
            exe_path=Path(args.exe) if args.exe else None,
            timeout=float(args.timeout),
            screenshot_path=Path(args.screenshot) if args.screenshot else None,
            in_place=bool(args.in_place),
            keep_temp=bool(args.keep_temp),
        )
        ok = exit_code == EXIT_SUCCESS
        error_obj: JsonDict | None = None
        if not ok:
            error_obj = {
                "code": "runtime_inspection_failed",
                "message": (
                    "Runtime or console errors detected"
                    if (data.get("runtime_errors") or data.get("console_errors"))
                    else "Game did not complete Scene_Boot before timeout"
                ),
            }
        if args.json:
            _emit_json(ok=ok, command="inspect", exit_code=exit_code, data=data, error=error_obj)
        else:
            status_label = "OK" if ok else "FAILED"
            print(
                f"{status_label}: title={data.get('title')!r}, scene={data.get('scene')}, "
                f"runtime_errors={len(data.get('runtime_errors', []))}, "
                f"console_errors={len(data.get('console_errors', []))}"
            )
        return exit_code

    except KeyboardInterrupt:
        if json_requested:
            _emit_json(
                ok=False,
                command="inspect",
                exit_code=EXIT_CANCELLED,
                data={},
                error={"code": "cancelled", "message": "Operation interrupted by SIGINT"},
            )
        else:
            print("Interrupted (SIGINT)", file=sys.stderr)
        return EXIT_CANCELLED

    except CliError as err:
        if json_requested:
            error_obj = {"code": err.code, "message": err.message}
            if err.details is not None:
                error_obj["details"] = err.details
            _emit_json(ok=False, command="inspect", exit_code=err.exit_code, data={}, error=error_obj)
        else:
            print(f"Error [{err.code}]: {err.message}", file=sys.stderr)
        return err.exit_code

    except OSError as err:
        if json_requested:
            _emit_json(
                ok=False,
                command="inspect",
                exit_code=EXIT_FATAL,
                data={},
                error={"code": "io_error", "message": str(err)},
            )
        else:
            print(f"Fatal IO error: {err}", file=sys.stderr)
        return EXIT_FATAL

    finally:
        if is_main_thread and previous_handler is not None:
            signal.signal(signal.SIGINT, previous_handler)


if __name__ == "__main__":
    raise SystemExit(main())
