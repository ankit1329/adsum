# Architecture

Adsum is one Windows executable. The Rust core does the work, and two web views draw the windows.

## Processes

| Process | Runs | Why it is separate |
|---|---|---|
| `adsum.exe` | Always | Orb, tray, shortcuts, capture, requests. About 8 MB when idle. |
| `adsum.exe --stt-worker` | Only while audio is on | Speech recognition. Ending the process gives all its memory back to Windows. |
| WebView2 | From when the ask window or Settings opens until a while after it closes | The user interface |

## From sense to answer

1. **Capture.** Audio goes into a 30-second memory buffer. Speech is cut at pauses into pieces of at most 8 seconds and decoded locally. The screen is read only when you ask.
2. **Reduce.** Screen text comes from UI Automation. OCR and an image are used when that gives too little. Large files are cut to the parts that match the question.
3. **Choose.** The context tray shows each piece and its size in tokens. Anything you remove is left out.
4. **Ask.** One streaming request goes to the Claude API. The stable part of the session is cached to keep repeat questions cheap.
5. **Remember.** Long transcripts are condensed into a running summary. If memory is on, a summary of the session is stored in a local SQLite database.

## Code map

Everything below is in `app/src-tauri/src/`.

| Area | Files |
|---|---|
| Startup, state, commands | `lib.rs`, `main.rs` |
| Orb and windows | `orb.rs`, `panel.rs`, `picker.rs` |
| Audio and speech | `audio.rs`, `stt.rs`, `sttw.rs`, `engine.rs`, `models.rs`, `tiering.rs`, `ptt.rs` |
| Screen | `vision.rs`, `screentext.rs`, `guard.rs` (block list) |
| Files | `files.rs`, `winfile.rs` |
| Asking | `ask.rs`, `ctx.rs`, `thread.rs`, `condense.rs`, `usage.rs` (cost and budget) |
| Memory | `memory.rs`, `chats.rs` |
| Automatic behaviour | `hints.rs`, `autopilot.rs`, `meeting.rs` |
| Upkeep and diagnostics | `hygiene.rs`, `diag.rs`, `selftest.rs`, `mock.rs` |

The interface is in `app/src/`: `surface.ts` is the ask window, `settings.ts` is Settings, and `devmock.ts` stands in for the Rust core when you open the pages in a normal browser.

## Speech model choice

*Auto* starts with Moonshine Tiny. If the microphone stays noisy for 20 seconds it switches to Base, and returns to Tiny after a minute of clean sound. Parakeet runs only if you pick it, or if you turn on the accurate re-check.
