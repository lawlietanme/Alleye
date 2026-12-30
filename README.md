# Alleye

**Alleye** is a lightweight, zero-GPU (pure Win32 GDI) native Windows file search tool inspired by Voidtools **Everything** — built in Rust to search **both local PC drives (NTFS MFT / USN Journal) and network SMB / Synology NAS shares** at sub-10ms speed.

Author: **Vu Tuan Anh - base Everything Voidtool**

## Features / Tính năng
- **Everything-class local speed**: NTFS MFT + USN Journal enumeration when run as Administrator, with automatic multi-threaded Win32 fallback.
- **First-class NAS / SMB support**:
  - Auto-discovers mapped network drives (`Y:`, `Z:`, ...) and resolves canonical UNC paths.
  - Real-time live patching (`< 10 ms`) via `ReadDirectoryChangesW` (`Added` / `Modified` / `Renamed` / `Removed`) without rescanning the whole share.
  - Automatic incremental directory-mtime sync on startup and after reconnect/overflow.
  - Offline snapshot cache (`ALLEYE01 v2`, atomic `ReplaceFileW`).
- **0% GPU, ~0.9 MB standalone `.exe`**: Pure Win32 GDI dark matte UI, zero external DLL dependencies.
- **4 view modes**: `Details`, `Small`, `Medium`, `Large` with async Windows Shell thumbnail previews.
- **Vietnamese Unicode (NFC & NFD)** case-insensitive search, `pc:` / `nas:` / `ext:` / `path:` / `!exclude` / `"phrase"` filters.
- **Background System Tray & Windows AutoStart**: Closing (`X`) hides to tray; optional `AutoStart: ON/OFF` toggle launches with `--background`.
- **Portable mode**: Keep `portable.txt` next to `Alleye.exe` to store `alleye.db` and `custom_sources.txt` inside `.\data\`.

## CLI & MCP for AI Agents
Portable releases ship with both:
- **`Alleye.exe`** — GUI desktop app (`0% GPU`, pure Win32 GDI).
- **`alleye-cli.exe`** — console CLI & minimal stdio MCP server (no pipe workaround needed in PowerShell).

```powershell
# Token-optimal CLI (0 idle schema tokens, compact TSV output)
.\alleye-cli.exe --search "nas: sản phẩm" --limit 20
.\alleye-cli.exe --stats
.\alleye-cli.exe --search "ext:psd tết" --json --db "C:\path\to\alleye.db"

# Minimal stdio MCP server (2 tools: alleye_search, alleye_stats)
.\alleye-cli.exe --mcp
```

## Build from Source
Requires Rust (`stable-x86_64-pc-windows-gnu`) and MinGW/WinLibs (`windres.exe`, `dlltool.exe`):

```powershell
cargo test --workspace
cargo build --release --workspace
```

The standalone binary is produced at `target\release\alleye-app.exe`.

## Code Signing Policy
Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

- **Team roles**: Author / Reviewer / Approver — Vu Tuan Anh (`@lawlietanme`)
- **Privacy statement**: This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

## License
MIT License — see [LICENSE](LICENSE).
