# Adsum brand assets

## Colour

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

Type: Sora for headlines, Inter for everything else. The wordmark is drawn as paths and needs no font.

## Files

| Path | What |
|---|---|
| `svg/` | SVG masters: mark, wordmark, lockups, app icons, orb states, tray, favicon, sense icons |
| `png/` | Transparent rasters: `app-icon/`, `app-icon-3d/`, `orb/`, `logo/`, `web/`, `tray/` |
| `ico/` | App icon, favicon and tray icons for light and dark taskbars |
| `canvas/project/` | Source of the brand canvas |
| `source/` | The generator. Run `npm install`, then `npm run all`, to rebuild every SVG, PNG and ICO |

## Rules

- **App and installer icon:** `ico/adsum-app.ico`, or `png/app-icon/adsum-ink-rounded-*.png`. macOS uses the `squircle` set.
- **Orb:** `svg/orb-{idle,ears,eyes,camera,full}.svg`. It must always show every sensor that is on. Camera always shows the coral dot.
- **Tray:** `ico/adsum-tray-{idle,listening,seeing,full}-{dark,light}-taskbar.ico`.
- **Sense icons:** `svg/sense-*.svg`, on a 24 px grid with a 1.75 stroke.
- **3D art** is for hero images and store pages. Do not use it inside the product.
