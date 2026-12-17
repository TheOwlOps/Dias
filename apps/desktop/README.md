# 🖥️ Dias Desktop (`apps/desktop`)

<img alt="Area: desktop" src="https://img.shields.io/badge/area-desktop-24c8db" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

The native desktop app for Dias: a Tauri 2 shell with a React +
TypeScript UI, and the Dias core (`braining/core`) running
**in-process** — the agent engine, tools, providers, and the local HTTP
API all live in the same process as the window. There is no separate
backend to start and no Python sidecar.

## Run it

Requirements: Rust (stable), Node.js 20+, and your platform's Tauri
prerequisites — see [docs/BUILD.md](../../docs/BUILD.md) and
[docs/DESKTOP_BUILD.md](../../docs/DESKTOP_BUILD.md).

```bash
cd apps/desktop
npm ci
npm run tauri dev     # development window with hot reload
npm run tauri build   # production bundle (src-tauri/target/release/bundle/)
```

On boot the app starts the core's API server on `127.0.0.1:18080`
(override with `DIAS_API_PORT`). The API requires the per-install token
stored at `$DIAS_HOME/.api_token`; the desktop shell attaches it to
every call automatically. Other clients must present it themselves
(`Authorization: Bearer <token>`).

## Tests

```bash
npm test              # vitest suite
npm run typecheck     # tsc --noEmit
```

The core has its own suite: `cargo test -p dias-core` from the repo root.

## Layout

```
apps/desktop/
├── index.html
├── src/
│   ├── App.tsx            # app shell: sidebar, chat, panels, dialogs
│   ├── main.tsx
│   ├── components/        # chat view, bot panel, group workspace,
│   │                      # marketplace, connections, settings, …
│   ├── lib/               # typed API client (api.ts) + shared logic
│   ├── hooks/
│   ├── tokens/            # design tokens (theme.css) + shared CSS
│   └── styles/            # feature stylesheets
├── src-tauri/             # Rust shell: window, tray, updater, core boot
└── public/                # locales (8 languages, nested JSON), assets
```

## Design

Dark-first interface built on the tokens in `src/tokens/theme.css`
(background `#000000`, panels `#0e0e0e`, borders at 9% white, white
accent). The UI ships in 8 languages; locale files live in
`public/locales/*.json` as **nested** JSON with full key parity across
all languages.

## Honest-behavior notes

- **No fake data.** Empty states are empty; errors surface as inline
  cards with the real failure — never invented rows.
- **Approvals are payment-only.** Every action a bot takes is
  classified and written to the audit trail; only payment actions
  pause for the owner's approval.
- **Work is visible.** While a bot works, the UI shows a single quiet
  status line, and tool calls stay visible in the transcript — the
  app does not hide what a bot did.

---

<p align="center"><sub>📚 <a href="../../docs/README.md">Documentation index</a> · <a href="../../README.md">Dias README</a></sub></p>
