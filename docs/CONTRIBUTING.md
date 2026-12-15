# 🤝 Contributing to Dias

Thanks for helping make Dias better. This guide covers the essentials: setting up your environment, code style, testing expectations, and the pull-request process.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" />

---

## Development setup

Dias is a Rust + TypeScript project: the core is Rust (`braining/dias-core`), the desktop UI is React + Tauri (`dias-desktop/`). There is no Python backend to install.

**Option 1 — Devbox (recommended, reproducible):**

```bash
git clone https://github.com/TheOwlOps/Dias.git
cd Dias
devbox shell        # provides nodejs_22, git, curl, rustup (see devbox.json)
```

**Option 2 — Manual:**

```bash
git clone https://github.com/TheOwlOps/Dias.git
cd Dias
# Rust: install rustup, then the stable toolchain
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup default stable
# Desktop UI dependencies
cd dias-desktop && npm ci
```

On Linux, the desktop build also needs the Tauri system libraries — see [DESKTOP_BUILD.md](DESKTOP_BUILD.md) §1.

**Option 3 — Docker (headless core only):**

```bash
docker compose up --build   # or: podman compose up -d --build
```

See [docker-deploy.md](docker-deploy.md) for what this mode does and does not cover.

Verify your setup:

```bash
cargo test -p dias-core                 # core test suite
cd dias-desktop && npm test             # vitest suite
npm run typecheck                       # tsc --noEmit
```

---

## Code style

- **Rust:** `cargo fmt` formatting and clippy-clean (`cargo clippy --workspace --all-targets -- -D warnings` — CI enforces both).
- **TypeScript:** strict mode; no `any` without justification.
- **Comments:** explain *why*, invariants, and safety boundaries; don't narrate what the next line does, and don't leave stale comments behind when behaviour changes. License attributions stay verbatim.
- **No decorative code:** every module must sit on a real execution path. Unwired code gets removed, not parked.
- **Terminology:** use Dias's own terms for its concepts (roster, Primary Bot, ToolDeck, Goal Runner, routines, the secret shield) in code, comments, and docs.

---

## Testing

- Rust changes ship with tests in the same crate (`cargo test -p dias-core`, or `cargo test --workspace` for cross-crate work).
- Desktop changes ship with vitest coverage where the surface is testable (`npm test` in `dias-desktop/`), and must typecheck (`npm run typecheck`).
- Mock external calls — no live API calls in tests.
- Test files assert real behaviour; mark skips explicitly when an optional dependency is missing.
- The `evals/` suites evaluate bot behaviour end-to-end; they complement, not replace, the unit suites above.

> [!IMPORTANT]
> Invariants your change must not break are listed in the repo's `AGENTS.md` — per-bot isolation, payments-only approvals, the secret shield, bot-to-bot caps, and the nested-JSON locale rule (UI strings in `dias-desktop/public/locales/*.json` are a nested tree with parity across all 8 languages; never flatten them). Read it before touching those areas.

---

## Pull requests

1. **One feature per PR.** Keep diffs focused and reviewable — one commit per logical change.
2. **Include tests** for all new behaviour.
3. **Update docs** if you add anything user-facing.
4. **CI must pass:** `.github/workflows/ci.yml` runs the desktop UI build (typecheck + Vite build) and the Rust job (`cargo fmt --check`, clippy with `-D warnings`, `cargo test --workspace`).

### Before you open a PR

- [ ] Tests pass locally (`cargo test -p dias-core`; `npm test` + `npm run typecheck` in `dias-desktop/`)
- [ ] UI changes include before AND after evidence of the same scenario, viewport, and theme, with base and change revisions recorded (binding rule in the repo's `AGENTS.md`; after-only counts as incomplete)
- [ ] Docs updated (if user-facing)
- [ ] No new dependencies without discussion
- [ ] Commit messages describe *what changed and why*

### After review

Maintainers may request changes — that's normal and not a rejection. Push follow-up commits to the same branch; once approved, we'll squash-merge.

---

## Reporting issues

Open an issue with:

- What you expected vs. what happened
- Steps to reproduce (minimal, please)
- Environment: OS, Rust/Node versions, relevant config (redact secrets)
- Logs or tracebacks, if any

> [!WARNING]
> Security issues: **do not open a public issue** — contact the maintainers privately.

---

## License

By contributing, you agree your work is licensed under the [MIT License](../LICENSE).

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
