# Kerkenez Installer

Lightweight, zero-idle native Windows installer, multi-app queue, and update checker for the **KerkenezDev** suite.

- **Zero idle RAM:** Startup checks (`--startup-check`) run in pure Rust + WinHTTP + Win32 Registry and exit in ~50 ms without initializing WebView2 or a tray icon when everything is up to date.
- **Single-file Hub UI:** Embedded Edge WebView2 Hub (~2.2 MB single EXE) with strict local CSP (`connect-src 'none'`), Light/Dark theme, unified **Desktop Suite** / **Specialized** / **Gaming** filters, multi-select batch install, sequential FIFO Queue Dock, and slide-over App Inspector.
- **Verified downloads:** Strictly allowlists `https://github.com/KerkenezDev/<Repo>/releases/download/` over HTTPS (no HTTP downgrade) and verifies 64-hex SHA-256 digests with Windows CNG (`BCrypt`) before staging.
- **Safe atomic swaps & UAC on demand:** Stages updates as `_new`, prompts before closing/relaunching running apps, elevates only when an app requires Admin/`HKLM` or an elevated process is running, rotates 1 `_old` backup, and heals shortcuts + `Uninstall` registry keys (`HKCU` & `HKLM`).
- **Self-updating ("Always Last"):** Tracks its own releases from `https://kerkenez.dev/releases.json`, applies itself last after all other queued updates finish, swaps cleanly, and relaunches itself.
- **Companion CLI management:** Optionally installs/updates companion CLI tools (`kmail.exe`, `knews.exe`, `kticket.exe`, `kuni.exe`, `kperipheral.exe`, etc.) into `%LOCALAPPDATA%\Programs\Kerkenez\bin` and adds it to user `PATH`.

## Download

Grab the latest `KerkenezInstaller.exe` from [GitHub Releases](https://github.com/KerkenezDev/KerkenezInstaller/releases/latest).

On first launch, Kerkenez Installer guides you through optional permanent installation to `%LOCALAPPDATA%\Programs\Kerkenez\KerkenezInstaller\`, Start Menu / Desktop shortcuts, and enabling the zero-idle Windows startup update check.

## CLI Usage

```powershell
KerkenezInstaller                              # Open the Hub UI
KerkenezInstaller --startup-check              # Silent startup check (tray only if updates exist)
KerkenezInstaller --check [--json]             # Compare installed apps vs https://kerkenez.dev/releases.json
KerkenezInstaller --status [--json]            # List installed Kerkenez apps across HKCU & HKLM
KerkenezInstaller --prereqs <KeyOrRepo>        # Inspect .NET / Windows build / Desk profile prerequisites
KerkenezInstaller --install <KeyOrRepo> [--dir <Dir>] [--no-cli] [--no-start-menu] [--no-desktop] [--yes]
KerkenezInstaller --update <KeyOrRepo> [--yes]
KerkenezInstaller --update-all [--yes]
KerkenezInstaller --uninstall
```

## Building from Source

Requires Rust (stable `x86_64-pc-windows-msvc` toolchain) and Visual Studio Build Tools on Windows 10/11:

```powershell
cargo test --locked
cargo build --release --locked
```

## License

MIT — see [LICENSE](LICENSE).
