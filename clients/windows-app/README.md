# Freefall for Windows (tray app)

A tray icon and a small bar that floats above your windows. Type a request
(or hold Ctrl+Alt+Space and speak), and Freefall works on it with the
brain. It is built on the same client as `freefall-windows`
(`clients/windows`): the same capture, UI Automation, input and safety
code, with a window around it.

```
cargo build --locked --release --manifest-path clients/Cargo.toml -p freefall-app
target/release/freefall-app.exe
```

## What it does

- **The bar.** Mode, a request box (Enter sends it), Talk, Stop and Hide.
  Its second line says what Freefall is doing. It stays on top, can be
  dragged anywhere, and is left out of screen capture, so the model never
  sees it. Ctrl+Alt+F brings it back; clicking the tray icon shows or hides it.
- **The tray menu.** Show the bar; Mode; Model (your ChatGPT plan
  through Codex, Qwen3-VL 8B on this computer through Ollama, or the
  scripted demo; switching restarts the brain the app started). The local
  model is the instruct build: the thinking build answers only in its
  hidden reasoning through Ollama's OpenAI API. What Freefall sees (the whole
  screen, or only one running app); Allow drive mode; Start or Stop
  sharing; Quit.
- **Consent.** Before anything is sent to a model provider in the cloud,
  Freefall says what it sends and to whom, and asks once per provider.
  Decline and it connects to nothing. Local models are not asked about.
  Drive mode (your mouse and keyboard) has its own question, asked when
  you first choose it; until then, drive runs as background.
- **Where it acts.** A blue ring flashes for a second where Freefall is
  about to click (in dry run, where it would have). It lets clicks
  through and is left out of screen capture.
- **Confirmations.** When the brain asks before a step (sending,
  deleting, buying, a risky key), the bar shows the step with Allow and
  Deny and counts down; no answer in time is a denial. The session keeps
  running while it waits.
- **Stopping.** Stop ends the request and lets go of anything held. Esc
  twice stops everything and denies whatever is waiting. Moving the
  mouse or typing takes control back in drive mode.
- **Voice.** Hold Ctrl+Alt+Space (or press Talk, then Send) to speak.
  The microphone is recorded only while you hold it, at 24 kHz, and sent
  to the brain, which turns it into text on this computer (`--stt`).
  Replies are spoken with the Windows voice.
- **The brain.** If nothing listens on the brain's port, the app starts
  `freefall serve` in WSL (the default) and stops it when you quit. With
  `start_in_wsl: false` it expects a brain you started yourself.

## Settings

`%APPDATA%\Freefall\app.json`, written by the app:

```json
{
  "mode": "background",
  "private_app": "notepad",
  "drive_consent": false,
  "shared_with": ["OpenAI"],
  "brain": {
    "start_in_wsl": true,
    "wsl_freefall": "~/.venvs/freefall-brain/bin/freefall",
    "port": 8765,
    "provider": "chatgpt:",
    "stt": "parakeet:v3"
  }
}
```

`provider: "chatgpt:"` uses the Codex CLI signed in inside WSL. The
brain's log is `~/ff-runs/app/brain.log` in WSL.

For tests, `FREEFALL_APP_SETTINGS` points at another settings file, and
`FREEFALL_APP_SHOW_IN_CAPTURE=1` lets screenshots include the bar.

## Tested

On Windows 11 Pro 26200 with the brain in WSL, against Notepad:

| What | How | Result |
|---|---|---|
| Bar, layout, DPI, tray icon | screenshots | works |
| Brain started in WSL and stopped on quit | `ss -ltn` | stops within 1 s of quitting |
| A typed request, dry run | scripted model | "Done: open the calculator" |
| Confirmation: Deny after 48 s | scripted model | session kept; task not done |
| Confirmation: Allow | scripted model | task done |
| Voice: request to text to task | `examples/send_wav.rs`, a 2.6 s spoken WAV, Parakeet | task "Type hello world in notepad" |
| Action ring | demo model, dry run, screenshots | ring at the planned point, gone after 1 s |
| Switching the model | Model menu command | brain restarted with the new provider; old one exited |
| Screen readers | native UI Automation (CUIAutomation) | Mode, Request, Talk, Stop, Hide named; Stop disabled when idle |
| Local model | Qwen3-VL 8B instruct in Ollama, dry run on Notepad | answers in 0.7 s; plans repeat themselves (model quality) |
| Unit tests | `cargo test -p freefall-app` | 10 pass |

Not yet tested here: the cloud-provider consent answered by a person,
a real Codex request through the app, the microphone itself (WASAPI),
spoken replies, drive mode with takeover through the app.

Background key presses reach Windows 11 Notepad (its `RichEditD2DPT` editor) since
`winlist::edit_child`: tested with an allowed `press return`.
