# Contributing

Thanks for helping. Adsum is an early preview built part-time, so clear bug reports are worth as much as code, and replies can take a while. Before writing a large change, open an issue so nobody wastes effort.

## Reporting a bug

Use the [bug form](https://github.com/ankit1329/adsum/issues/new/choose). Say what you did, what you expected and what happened. For a security problem, follow [SECURITY.md](SECURITY.md) instead.

## Development setup

You need Windows 10 or 11, Node.js 20+, Rust (stable, MSVC) and the Visual Studio C++ build tools.

```powershell
cd app
npm ci
```

**Interface only.** This opens the real pages in your browser with made-up data, and needs neither Rust nor an API key:

```powershell
npm run dev
```

Then open `http://localhost:1420/panel.html?open=1&chat=1&audio=1` or `http://localhost:1420/settings.html`. The other options are listed at the top of `app/src/devmock.ts`.

**The whole app:**

```powershell
npm run build
cd src-tauri
cargo build --release --features tauri/custom-protocol
```

Run `npm run build` first. The executable embeds its output, so skipping it gives you an old interface.

Set `ADSUM_MOCK_ASK=1` before starting the app to get canned answers without spending API credit.

## Before you open a pull request

```powershell
cd app
npm run build
cd src-tauri
cargo test --lib
```

- Keep each pull request to one change, and say how you tested it.
- Add a test when you change logic that can be tested without a device.
- A sense must never turn on without the user choosing it, and must always be visible while it is on.
- If a change sends or stores anything new, update [docs/privacy.md](docs/privacy.md) in the same pull request.
