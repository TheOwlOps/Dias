# 🔨 Building Dias from Source

How to build each Dias target locally: the desktop app, the standalone core server, and the mobile clients. All builds are local; no commit or push is involved.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## Targets

| Target | Directory | What it produces |
|---|---|---|
| Desktop app | `dias-desktop/` | Tauri bundle — the Rust core (`braining/dias-core`) runs in-process; no separate backend install needed |
| Core server (headless) | `braining/dias-core/` | `dias-core-server` binary (plus the `dias-mcp` binary from the same package) serving the API on `127.0.0.1:18080` |
| Mobile | `dias-mobile/` | A no-build-step web client (`index.html`) and the Android app sources in `dias-mobile/android/` (Kotlin + Compose) |
| Docker image | repo root | `dias-core-server` + browser sidecar as one container — see [docker-deploy.md](docker-deploy.md) |

> [!NOTE]
> There is no Python backend target. The core, the desktop shell, and the gateway crates (`braining/gateway`, `braining/cli`, `braining/perf/*`) are Rust; the workspace members are listed in the root `Cargo.toml`.

---

## 1. Prerequisites

### All targets

- **Node.js ≥ 20**, npm ≥ 10 (`dias-desktop/package.json` engines; CI uses Node 22)
- **Rust stable** (via `rustup`)
- Git

### Easiest setup (recommended)

```bash
devbox shell        # provides nodejs_22, git, curl, rustup (see devbox.json)
```

### Desktop only (Tauri)

- **Linux system deps** (Debian/Ubuntu — same as CI):

  ```bash
  sudo apt-get update && sudo apt-get install -y \
    libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf
  ```

  Fedora/RHEL: `webkit2gtk4.1-devel`, `libappindicator-gtk3-devel`, `librsvg2-devel`, `patchelf`. Arch: `webkit2gtk-4.1`, `libappindicator-gtk3`, `librsvg`, `patchelf`.
- **Windows**: MSVC Build Tools (the `x86_64-pc-windows-msvc` target needs them), WebView2 (pre-installed on Windows 10 1803+/Windows 11).
- **macOS**: Xcode Command Line Tools (`xcode-select --install`).

> [!TIP]
> The Tauri updater public key is already set in `dias-desktop/src-tauri/tauri.conf.json` (`plugins.updater.pubkey`), so signed-update verification is wired up; the signing private key lives only in CI secrets.

---

## 2. Build: desktop app

```bash
cd dias-desktop
npm ci                            # or: npm install
npm run build                     # tsc && vite build -> dias-desktop/dist (frontend only)
npx tauri build                   # full app: frontend + Rust core, produces the installer bundle
npx tauri dev                     # dev mode (hot reload; devUrl http://localhost:5173)
```

Bundle output: `dias-desktop/src-tauri/target/release/bundle/` (`.AppImage`, `.deb` on Linux; `.msi`/NSIS `.exe` on Windows; `.dmg` on macOS).

`tauri.conf.json` (`dias-desktop/src-tauri/`): app id `com.theowlops.dias`, product name `Dias`. Keep the version in sync across `dias-desktop/package.json`, `dias-desktop/src-tauri/tauri.conf.json`, and `dias-desktop/src-tauri/Cargo.toml` (all three currently read `0.4.3`). Icons live in `dias-desktop/src-tauri/icons/` — a missing or corrupt icon aborts the bundle step. See [DESKTOP_BUILD.md](DESKTOP_BUILD.md) for the full desktop guide, including release builds and `latest.json`.

Checks:

```bash
npm test                          # vitest suite
npm run typecheck                 # tsc --noEmit
```

---

## 3. Build: core server (headless)

```bash
cargo build -p dias-core --bins --release    # dias-core-server + dias-mcp
./target/release/dias-core-server            # serves http://127.0.0.1:18080
cargo run -p dias-core --bin dias-core-server   # dev run
```

The port comes from `DIAS_API_PORT` (default `18080`); all state lives under `$DIAS_HOME` (default `~/.dias`), including the API token at `$DIAS_HOME/.api_token`. See [API.md](API.md) for the surface this binary serves.

Checks:

```bash
cargo test -p dias-core
cargo test --workspace            # what CI runs, with fmt + clippy gates
```

---

## 4. Build: mobile

The web client in `dias-mobile/` has no build step — serve the folder statically and point it at a running core:

```bash
cd dias-mobile
python3 -m http.server 8080
```

The Android app sources live in `dias-mobile/android/` (Kotlin + Jetpack Compose, `applicationId com.theowlops.dias`, min SDK 26 / target SDK 34). Build them with a locally installed Gradle/Android SDK setup (`assembleDebug`); the tree does not ship a Gradle wrapper script.

---

## 5. Environment variables

| Variable | Default | Used by |
|---|---|---|
| `DIAS_API_PORT` | `18080` | Core server listen port |
| `DIAS_HOME` | `~/.dias` | All Dias state: settings, bots, channel state, `.api_token` |

Provider and channel settings live in Dias's own settings storage inside `$DIAS_HOME`, not in environment variables.

---

## 6. Troubleshooting

| Symptom | Cause / fix |
|---|---|
| `npx tauri build` fails with GTK/WebKit errors on Linux | Missing system deps — install the `libwebkit2gtk-4.1-dev` etc. list in §1. `cargo` errors mentioning `gdk`/`soup` always mean this. |
| `npm run build` fails in `dias-desktop` | Run `npm ci` first; check Node ≥ 20 (`node -v`). `tsc` errors are real — fix them, don't bypass. |
| Bundle step fails: icon missing | `dias-desktop/src-tauri/icons/` must contain `32x32.png`, `128x128.png`, `128x128@2x.png`, `icon.icns`, `icon.ico`. |
| Core server won't start, port in use | Another core (or the desktop app's embedded core) already holds the port. Stop it, or set `DIAS_API_PORT` to a free port. |
| Desktop app launches but shows connection error | The desktop embeds its own core; a connection error usually means the embedded core failed to bind or start — check the app log and for a stale process holding `18080`. |
| Windows unsigned MSI warning | Expected unless SignPath secrets are configured in CI. The workflow silently skips signing and still produces a working installer — see [CODE_SIGNING.md](CODE_SIGNING.md). |

---

## 7. Release process

Releases are produced by `.github/workflows/desktop.yml` (job `build` + `release`).

**Trigger** — either:

1. Push a tag `desktop-v<X.Y.Z>`: `git tag desktop-v0.4.3 && git push origin desktop-v0.4.3` — tag pushes build all four targets.
2. Manual: Actions → *Desktop Build* → *Run workflow*, enter the version (e.g. `0.4.3`, no `v` prefix). The `windows_only` input builds only the Windows leg to save Actions minutes.

**Version bump locations** (keep in sync before tagging):

- `dias-desktop/package.json` → `version`
- `dias-desktop/src-tauri/tauri.conf.json` → `version`
- `dias-desktop/src-tauri/Cargo.toml` → `version`

The release job creates/updates the GitHub release `v<X.Y.Z>` with the installers plus checksums, and publishes the updater manifest `latest.json` to the floating `desktop-latest` release. Re-running is idempotent — assets are re-uploaded with `--clobber`. The step-by-step release mechanics are in [DESKTOP_BUILD.md](DESKTOP_BUILD.md) §6.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
