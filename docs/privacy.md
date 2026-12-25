# Privacy

This page lists what Adsum reads, stores and sends. If the app does something that is not described here, that is a bug: please [report it](../SECURITY.md).

## What it can read, and when

Every sense is off when Adsum starts.

- **Microphone and system audio:** only while that sense is on.
- **Screen:** the window in front of you, when you ask a question. Nothing is read from a window that matches your block list.
- **Teams meeting window:** while system audio is on and a Teams call is open, Adsum checks that window every few seconds to see who is speaking, even if the screen sense is off. It reads captions, participant tiles and the highlight around the speaker, not the chat. Names are kept in memory during the call and appear next to transcript lines.
- **Camera:** a live preview while the sense is on, and one frame when you ask.
- **Files:** files you pick or drop. When the screen sense is on, Adsum may also read the document that is open in front of you.

**Source hints** look at which apps are using audio, the microphone or the camera, and at window titles, to suggest turning a sense on. They do not read content. You can turn them off, or choose to let them turn senses on for you.

Locking the PC or putting it to sleep stops every sense.

## What leaves your PC

Adsum talks to two services.

**Anthropic's Claude API**, using your own key:

| When | What is sent |
|---|---|
| You ask a question | The question, the chat so far, and the items in the context tray: transcript, screen text or image, camera frame, file excerpts, recalled memory |
| A transcript gets long | The older transcript lines, to be summarised |
| A session ends, or about every 30 minutes during one (memory on) | The session transcript or its running summary, to be summarised |
| Auto mode is unsure whether audio is worth keeping (smart content check on) | About a minute of transcript, at most 12 times an hour |

Audio recordings are never sent. How Anthropic handles API data is described in its [privacy centre](https://privacy.anthropic.com/).

**GitHub**, to download the speech models from the sherpa-onnx project the first time each one is needed.

There is no Adsum server, account, analytics or crash reporting.

## What is stored on your PC

Everything is in `%LOCALAPPDATA%\com.adsum.app`, except the API key.

| Data | Kept for |
|---|---|
| Chats and session summaries | 90 days by default, set by you. They are not encrypted by Adsum, so they are as private as your Windows account. |
| Raw transcripts | Not stored. They stay in memory and are lost when Adsum closes. |
| Settings and spending totals | Until you remove them |
| Speech models | Removed after 30 days without use, except the default one |
| API key | In Windows Credential Manager until you remove it |

**Diagnostics are off by default.** The debug log holds timings and errors only. *Include content* adds transcripts, questions and answers, deleted after 7 days. *Developer mode* also saves raw audio, frames and full requests, deleted after 3 days. Nothing is uploaded, but look through an export before you share it.

## Removing everything

**Wipe all Adsum data** in Settings removes the API key, the start-with-Windows entry and the whole data folder.
