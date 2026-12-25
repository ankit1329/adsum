<p align="center">
  <img src="docs/images/hero.png" alt="Adsum answering a question about a call, next to its floating orb" width="100%">
</p>

<h1 align="center">Adsum</h1>

<p align="center">
  <b>A live desktop assistant for Windows. Present when you call.</b><br>
  It can hear your meeting, see your screen and read your files, but only while you let it.
</p>

<p align="center">
  <a href="https://github.com/ankit1329/adsum/actions/workflows/ci.yml"><img src="https://github.com/ankit1329/adsum/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/status-early%20preview-FF8559" alt="Status: early preview">
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-14C8BD" alt="Platform: Windows 10 and 11">
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20Tauri%202-16344A" alt="Built with Rust and Tauri 2">
</p>

<p align="center">
  <a href="#what-it-does">What it does</a> ·
  <a href="#your-privacy">Privacy</a> ·
  <a href="#get-started">Get started</a> ·
  <a href="#shortcuts">Shortcuts</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#roadmap">Roadmap</a>
</p>

---

Adsum is a small orb that floats on your desktop. You switch on the senses you want, ask a question by typing or by voice, and get an answer based on what is being said and what is in front of you. When you are done, you switch them off.

> [!NOTE]
> **This is a hobby project and an early preview.** The main ideas work, but there are plenty of bugs still to iron out, and things will change. There is nothing to download: if you are curious, you are welcome to build it from source and try it. Updates come when time allows. [Tell me what breaks](https://github.com/ankit1329/adsum/issues/new/choose).

## What it does

**In a meeting:** "What did they just say about the deadline?" "What have we decided so far?" "Draft the follow-up."

**On your own:** "Why is this query slow?" "Explain what's on my screen." "Summarise this PDF."

| Sense | What Adsum gets |
|---|---|
| 🎙️ **Microphone** | What you say, turned into text on your PC |
| 🔊 **System audio** | Calls, videos and anything else you hear, turned into text on your PC |
| 🖥️ **Screen** | The window in front of you, read as text first and as an image when text is not enough |
| 📷 **Camera** | One frame per question: a whiteboard, a document, a device |
| 📎 **Files** | Office documents, PDFs, images, code and text that you pick or drop in |

And around that:

- **Ask by voice from anywhere.** Hold a shortcut, speak, release.
- **See what it will use.** The tray above the ask box lists everything that goes into the next question. Remove any item with one click.
- **Chats that remember.** Pick up earlier chats and ask about last week's meeting.
- **Speaker names in Teams** (experimental). While system audio is on, Adsum reads who is talking from the Teams call window.
- **Spending limit.** Set a monthly budget. Each answer shows its cost.
- **Light on your PC.** About 8 MB of memory while only the orb is showing.

<p align="center">
  <img src="docs/images/settings.png" alt="Adsum settings window" width="78%">
</p>

## Your privacy

Adsum can listen and watch, so you should know exactly what it does with that.

**Every sense starts off.** The orb always shows which ones are on, one shortcut stops all of them, and everything stops when you lock the PC or it goes to sleep.

| | Where it goes |
|---|---|
| Audio | Turned into text on your PC. The sound itself is never uploaded. |
| Transcript, screen, camera frame, files | Sent to Anthropic's Claude API **when you ask a question**, and only the items shown in the tray |
| Long transcripts and session memory | Also sent to the Claude API **in the background**, as text, to be summarised. Turn off *Remember sessions and chats* to stop session memory. |
| Smart content check (part of auto mode) | May send about a minute of transcript to decide whether listening is still useful. Can be turned off. |
| Your API key | Windows Credential Manager |
| Chats, summaries, settings | A folder on your PC. You can wipe all of it from Settings. |

There is no Adsum account and no Adsum server, and the app has no analytics or telemetry. Password managers, private browsing and banking windows are blocked by default, and you can add your own. The full list is in [docs/privacy.md](docs/privacy.md).

> [!IMPORTANT]
> Recording or transcribing a call may need everyone's consent where you live or work. That is your responsibility.

## Get started

**You need** Windows 10 or 11, an [Anthropic API key](https://console.anthropic.com/) (you pay Anthropic for what you use), [Node.js 20+](https://nodejs.org/), [Rust](https://rustup.rs/) and the [Visual Studio C++ build tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/).

```powershell
git clone https://github.com/ankit1329/adsum.git
cd adsum/app
npm ci
npm run build
cd src-tauri
cargo build --release --features tauri/custom-protocol
.\target\release\adsum.exe
```

The first build takes 10 to 20 minutes. Then:

1. Click the orb and open **Settings → API key** to paste your key.
2. Turn on a sense. The first time you use audio, Adsum downloads a speech model (about 120 MB).
3. Ask something.

## Shortcuts

All of these can be changed in Settings.

| Shortcut | Action |
|---|---|
| <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>A</kbd> | Open Adsum, or go back to the window you were in |
| <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>Q</kbd> | Hold to ask by voice |
| <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>P</kbd> | Pause everything, or resume what was on |
| <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>1</kbd> to <kbd>4</kbd> | Microphone, system audio, screen, camera |
| <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>0</kbd> | All senses together |

## How it works

```mermaid
flowchart LR
  subgraph PC["Your PC"]
    A["Microphone and<br>system audio"] --> S["Local speech<br>to text"]
    W["Screen window"] --> T["Text reader,<br>OCR as fallback"]
    F["Files and<br>camera frame"] --> C
    S --> C["Context tray:<br>you choose what is sent"]
    T --> C
    M[("Local memory")] --> C
  end
  C -->|"your question"| L["Claude API"]
  L -->|"streamed answer"| U["Answer"]
```

The core is Rust: a native window for the orb, audio capture, speech recognition in its own process, and Windows UI Automation for reading the screen. The ask window and Settings are TypeScript in WebView2, and load only when needed. See [docs/architecture.md](docs/architecture.md).

| Speech model | Good for | Download | Memory while listening |
|---|---|---|---|
| Moonshine Tiny (default) | Calls and quiet rooms | 119 MB | about 160 MB |
| Moonshine Base | Noisy microphones | 274 MB | about 300 MB |
| Parakeet TDT 0.6B | Best accuracy | 631 MB | about 760 MB |

## Known limits

- Expect bugs. Some parts have had little real-world testing: long calls with the microphone and system audio on together, unplugging a headset mid-call, and speaker names in Teams.
- Windows only.
- Speech recognition is in English only.
- No installer or ready-made build is provided.
- Speaker names work only with the new Teams app.

## Roadmap

- [ ] Signed installer and automatic updates
- [ ] A choice of AI providers
- [ ] Wake word
- [ ] Spoken answers
- [ ] Connectors: Jira, mail, Teams, GitHub
- [ ] macOS

The thinking behind the product is in [docs/vision.md](docs/vision.md). Changes are listed in the [changelog](CHANGELOG.md).

## Contributing

Bug reports are the most useful thing right now. This is a hobby project, so replies can take a while. See [CONTRIBUTING.md](CONTRIBUTING.md) to set up a development build, and [SECURITY.md](SECURITY.md) to report a vulnerability privately.

## Licence

No open-source licence has been chosen yet. You are welcome to read the code and build it to try it out, but all other rights are reserved.

## Credits

Built on [Tauri](https://tauri.app/), [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [Moonshine](https://github.com/moonshine-ai/moonshine), [NVIDIA Parakeet](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v2) and [SQLite](https://sqlite.org/).

<p align="center"><sub><i>Adsum</i> is Latin for "I am here".</sub></p>
