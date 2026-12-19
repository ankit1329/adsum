# Adsum

A live desktop assistant. A floating icon sits on the screen, quiet by default. You switch on its senses (microphone, system audio, screen, camera, photos and video) and ask for help by voice or text, in meetings and when working alone. Connectors (Jira, mail, Teams, GitHub) come later.

*Adsum* is Latin for "I am here". Tagline: **Present when you call.**

Nothing is decided yet except the senses. Architecture, platform, stack and connectors are open.

## What is in this folder

| Path | What |
|---|---|
| `VISION.md` | The product vision, in plain words. No technical decisions. |
| `brand/svg/` | 44 SVG masters: mark, wordmark, lockups, flat and 3D icons, orb states, tray, favicon, sense icons |
| `brand/png/` | Rasters with transparent backgrounds: `app-icon/` (16 to 1024), `app-icon-3d/`, `orb/` (5 states), `logo/`, `web/` (favicons, apple-touch, android), `tray/` (4 states x light/dark taskbar, 16 to 48 px) |
| `brand/ico/` | `adsum-app.ico` (16 to 256), `favicon.ico`, and 8 tray `.ico` files (4 states x light/dark taskbar) |
| `brand/canvas/project/` | Source of the brand canvas (8 sheets). |
| `brand/source/` | The generator. `npm install`, then `npm run all` rebuilds every SVG, PNG and ICO |

## Using the brand in the app

- **App and installer icon:** `brand/ico/adsum-app.ico`, or `brand/png/app-icon/adsum-ink-rounded-*.png`. macOS uses the `squircle` set.
- **Floating orb:** `brand/svg/orb-{idle,ears,eyes,camera,full}.svg`. The orb must always show every sensor that is on. Camera always shows the coral dot.
- **Tray:** `brand/ico/adsum-tray-{idle,listening,seeing,full}-{dark,light}-taskbar.ico`.
- **Sense icons:** `brand/svg/sense-*.svg` (24 px grid, 1.75 stroke, `currentColor` after you edit the stroke).
- **Hero and store art:** the `3d` files. Never inside the product UI.

## Colour

Deep navy and teal, tuned for a live product.

| Name | Hex | Use |
|---|---|---|
| Ink | `#0A1E2C` | App chrome |
| Navy | `#16344A` | Raised surfaces |
| Bone | `#F4F8FA` | Light surfaces |
| Teal | `#14C8BD` | The dot, links, live state |
| Deep Teal | `#0C9189` | The dot on light backgrounds |
| Aqua | `#5BE8DC` | Ears, live audio on dark |
| Coral | `#FF8559` | Eyes, alerts, camera warning |
| Slate | `#3F5B72` | Secondary text on light |

Type: Sora (headlines), Inter (everything else). The wordmark is drawn as paths and needs no font.

## Still to do

- Trademark and domain check for "Adsum".
- A macOS `.icns` (needs a Mac, or a converter, from `brand/png/app-icon/adsum-ink-squircle-*.png`).
