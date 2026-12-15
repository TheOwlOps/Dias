---
name: cua-sandbox
description: Use Cua (`cua_computer`) to run isolated OS VM / Docker desktop sandboxes (Linux XFCE, Ubuntu, macOS Lume, Cua Cloud) for risky GUI automation, untrusted installs, and full desktop workflows without touching the owner's host screen.
---

# Cua Isolated Desktop Sandbox (`cua_computer`)

Use `cua_computer` whenever a task needs a full OS desktop environment isolated from the owner's host machine (installing untrusted software, running GUI apps in Linux/macOS/Windows VMs, or testing desktop flows safely).

## Workflow

1. **Check status first**: call `cua_computer` with `{ "action": "status" }`.
   - If `reachable: false` and `docker_available: true`, start an isolated Docker desktop container with `{ "action": "start_sandbox" }` (defaults to `trycua/cua-xfce:latest` on `http://127.0.0.1:8000` with noVNC on `http://127.0.0.1:6901`), wait a few seconds, then re-check `status`.
   - If the owner runs `python -m computer_server --port 8000` or a Lume/Cloud VM, configure its URL in **Desktop Control → Cua Sandbox VM** (`$DIAS_HOME/cua.json`).
2. **Observe before acting**:
   - Call `{ "action": "screenshot", "question": "Describe visible windows and target coordinates" }` or `{ "action": "accessibility_tree" }` before clicking.
3. **Act deterministically**:
   - Prefer `{ "action": "run_command", "command": "..." }` for file/package/CLI operations inside the sandbox.
   - Use `click`, `drag`, `scroll`, `type`, `hotkey`, `clipboard`, and `open` for GUI steps.
4. **Verify & clean up**:
   - Take a final `screenshot` to confirm the visual outcome.
   - When the sandbox is no longer needed, call `{ "action": "stop_sandbox" }` to free RAM.

## Safety rules

- Never use `desktop_*` (host screen) when the user explicitly asks for an isolated sandbox — use `cua_computer`.
- Respect the global Emergency Kill-Switch; if blocked, wait for the owner to resume.
