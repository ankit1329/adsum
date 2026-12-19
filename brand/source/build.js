const fs = require('fs');
const path = require('path');
const L = require('./lib.js');
const { C } = L;

const BRAND = path.resolve(__dirname, '..');
const PROJ = path.resolve(__dirname, '../canvas/project');
fs.mkdirSync(BRAND + '/svg', { recursive: true });
fs.mkdirSync(PROJ, { recursive: true });

// ------------------------------------------------------------------ exports
const out = {};
const add = (name, s) => { out[name] = s; };
add('mark-color-on-light.svg', L.markSvg(512, C.ink, C.tealD));
add('mark-color-on-dark.svg', L.markSvg(512, C.bone, C.signal));
add('mark-mono-ink.svg', L.markSvg(512, C.ink, C.ink));
add('mark-mono-bone.svg', L.markSvg(512, C.bone, C.bone));
add('wordmark-on-light.svg', L.wordmarkSvg(870, C.ink, C.tealD));
add('wordmark-on-dark.svg', L.wordmarkSvg(870, C.bone, C.signal));
add('wordmark-mono-ink.svg', L.wordmarkSvg(870, C.ink, C.ink));
add('lockup-horizontal-on-light.svg', L.lockupHSvg(1167, C.ink, C.tealD));
add('lockup-horizontal-on-dark.svg', L.lockupHSvg(1167, C.bone, C.signal));
add('lockup-horizontal-on-signal.svg', L.lockupHSvg(1167, C.ink, C.bone));
add('lockup-stacked-on-light.svg', L.lockupVSvg(870, C.ink, C.tealD));
add('lockup-stacked-on-dark.svg', L.lockupVSvg(870, C.bone, C.signal));
for (const k of ['ink', 'bone', 'signal', 'dusk']) {
  add(`icon-flat-${k}-rounded.svg`, L.flatTile(1024, k, 'round'));
  add(`icon-flat-${k}-squircle.svg`, L.flatTile(1024, k, 'squircle'));
  add(`icon-flat-${k}-circle.svg`, L.flatTile(1024, k, 'circle'));
}
add('icon-3d-glass-orb.svg', L.glassOrb(1024));
add('icon-3d-tile-ink.svg', L.glossTile(1024, 'ink'));
add('icon-3d-tile-signal.svg', L.glossTile(1024, 'signal'));
add('icon-3d-tile-bone.svg', L.glossTile(1024, 'bone'));
add('mark-3d-extruded.svg', L.extrudedMark(1024));
for (const s of ['idle', 'ears', 'eyes', 'camera', 'full']) add(`orb-${s}.svg`, L.orbState(s, 512));
add('tray-idle-light-taskbar.svg', L.trayIcon(64, '#0A1E2C', '#0A1E2C', 0.4));
add('tray-idle-dark-taskbar.svg', L.trayIcon(64, '#FFFFFF', '#FFFFFF', 0.4));
add('tray-active-dark-taskbar.svg', L.trayIcon(64, '#FFFFFF', C.signal));
add('tray-active-light-taskbar.svg', L.trayIcon(64, '#0A1E2C', C.tealD));
add('favicon.svg', L.favicon(64));
for (const k of ['mic', 'audio', 'screen', 'camera', 'media']) add(`sense-${k}.svg`, L.senseIcon(k, 96, C.ink));
for (const [n, s] of Object.entries(out)) fs.writeFileSync(`${BRAND}/svg/${n}`, s);

// ------------------------------------------------------------------ page helpers
const F = { d: "'Sora',system-ui,sans-serif", b: "'Inter',system-ui,sans-serif" };
const page = (title, w, h, bg, body) => `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>${title}</title>
<script src="./support.js"></script>
</head>
<body>
<x-dc>
<helmet>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600&family=Sora:wght@400;600;700&display=swap">
<style>
body{margin:0}
button{font:inherit}
</style>
</helmet>
<div style="position:relative;width:${w}px;height:${h}px;box-sizing:border-box;background:${bg};overflow:hidden;font-family:${F.b}">
${body}
</div>
</x-dc>
<script type="text/x-dc" data-dc-script data-props='{"$preview":{"width":${w},"height":${h}}}'>
class Component extends DCLogic {
  renderVals() { return {}; }
}
</script>
</body>
</html>
`;
const head = (title, sub, dark) =>
  `<div style="position:absolute;left:80px;top:64px;right:80px"><h1 style="margin:0;font-family:${F.d};font-weight:600;font-size:40px;letter-spacing:-.01em;color:${dark ? C.bone : C.ink}">${title}</h1><p style="margin:10px 0 0;font-size:17px;line-height:1.5;color:${dark ? C.mist : C.slate};max-width:760px">${sub}</p></div>`;
const abs = (x, y, w, h, inner, extra = '') => `<div style="position:absolute;left:${x}px;top:${y}px;width:${w}px;height:${h}px;${extra}">${inner}</div>`;
const card = ({ w, h, bg, bd, inner, title, cap, dark, r = 24 }) =>
  `<div style="width:${w}px;height:${h}px;box-sizing:border-box;border-radius:${r}px;background:${bg};${bd ? `border:1px solid ${bd};` : ''}display:flex;flex-direction:column;overflow:hidden"><div style="flex:1;display:flex;align-items:center;justify-content:center;min-height:0;position:relative">${inner}</div><div style="padding:0 22px 18px"><div style="font-family:${F.d};font-weight:600;font-size:15px;color:${dark ? C.bone : C.ink}">${title}</div><div style="font-size:13px;line-height:1.45;color:${dark ? C.mist : C.slate};margin-top:3px;min-height:38px">${cap}</div></div></div>`;
const row = (gap, items, extra = '') => `<div style="display:flex;gap:${gap}px;${extra}">${items.join('')}</div>`;
const lab = (t, dark) => `<div style="font-size:12px;font-weight:600;letter-spacing:.14em;text-transform:uppercase;color:${dark ? C.mist : C.slate}">${t}</div>`;

const boards = {};

// ------------------------------------------------------------------ 01 idea
{
  const w = 1440, h = 860;
  const meaning = (n, t, d) => `<div style="display:flex;gap:18px;align-items:flex-start"><div style="width:34px;height:34px;border-radius:17px;border:1px solid #3A566B;display:flex;align-items:center;justify-content:center;font-family:${F.d};font-weight:600;font-size:14px;color:${C.signal};flex:none">${n}</div><div><div style="font-family:${F.d};font-weight:600;font-size:17px;color:${C.bone}">${t}</div><div style="font-size:15px;line-height:1.45;color:${C.mist};margin-top:2px">${d}</div></div></div>`;
  boards['Brand.dc.html'] = page('Adsum: idea and primary logo', w, h, C.ink,
    abs(80, 80, 560, 700, `<div style="width:100%;height:100%;border-radius:40px;background:radial-gradient(circle at 50% 78%,rgba(20,200,189,.34),rgba(20,200,189,0) 58%),${C.night};display:flex;align-items:center;justify-content:center">${L.markSvg(330, C.bone, C.signal, 'Adsum mark')}</div>`) +
    abs(700, 80, 660, 700,
      `${lab('Adsum · brand system v1', true)}
       <div style="margin-top:26px">${L.wordmarkSvg(580, C.bone, C.signal, 'Adsum')}</div>
       <h1 style="margin:34px 0 0;font-family:${F.d};font-weight:600;font-size:30px;line-height:1.2;color:${C.bone}">Present when you call.</h1>
       <p style="margin:14px 0 0;font-size:18px;line-height:1.55;color:${C.mist};max-width:600px">Adsum is Latin for “I am here”, the word said at roll call. It is the whole promise of the assistant: quiet until you call, then fully present.</p>
       <div style="margin-top:40px;display:flex;flex-direction:column;gap:22px">
         ${meaning('1', 'The letter', 'An A drawn in one stroke, with no crossbar.')}
         ${meaning('2', 'The eye', 'A brow above a single point of attention.')}
         ${meaning('3', 'The presence', 'The dot is the assistant: here, listening, ready.')}
       </div>`));
}

// ------------------------------------------------------------------ 02 logo suite
{
  const w = 1440, h = 1200, cw = 405, ch = 290;
  const lk = (bg, inner, t, c, dark, bd) => card({ w: cw, h: ch, bg, bd, inner, title: t, cap: c, dark });
  const clear =
    `<svg xmlns="http://www.w3.org/2000/svg" width="320" height="170" viewBox="0 0 320 170" aria-hidden="true"><rect x="22" y="14" width="276" height="142" fill="none" stroke="${C.signal}" stroke-width="1.5" stroke-dasharray="5 5"/><rect x="70" y="52" width="180" height="66" fill="${C.sand}"/><g transform="translate(74 56) scale(.3)">${L.markSvg(1, '', '').replace(/^<svg[^>]*>|<\/svg>$/g, '')}</g><g transform="translate(160 160) "></g><g transform="translate(70 52) scale(.45)">${`<g transform="translate(0 40) scale(1.06) translate(-16.5 -49)">${L.markPaths(C.ink, C.tealD)}</g><g transform="translate(99 2)">${L.wmPaths(C.ink, C.tealD)}</g>`}</g></svg>`;
  // simple, honest clear-space figure: lockup inside a dashed box with margin = the mark's half-width
  const clearFig = `<svg xmlns="http://www.w3.org/2000/svg" width="340" height="150" viewBox="0 0 340 150" aria-hidden="true"><rect x="6" y="6" width="328" height="138" rx="4" fill="none" stroke="${C.signal}" stroke-width="1.5" stroke-dasharray="5 5"/><rect x="52" y="44" width="236" height="62" fill="${C.sand}"/><g transform="translate(52 46) scale(.6)"><g transform="translate(0 40) scale(1.06) translate(-16.5 -49)">${L.markPaths(C.ink, C.tealD)}</g><g transform="translate(99 2)">${L.wmPaths(C.ink, C.tealD)}</g></g><path d="M6 75 H52 M288 75 H334 M170 6 V44 M170 106 V144" stroke="${C.signal}" stroke-width="1.5"/></svg>`;
  const body = head('Logo suite', 'One mark, one wordmark, four ways to lock them up. Always use a supplied file; never redraw.', false) +
    abs(80, 190, 1280, ch * 2 + 32,
      row(32, [
        lk('#FFFFFF', L.lockupHSvg(280, C.ink, C.tealD, 'Adsum horizontal lockup'), 'Horizontal · on light', 'Default for documents, web headers and email.', false, '#D5DEE6'),
        lk(C.ink, L.lockupHSvg(280, C.bone, C.signal, 'Adsum horizontal lockup'), 'Horizontal · on dark', 'Default inside the app and on splash screens.', true),
        lk(C.signal, L.lockupHSvg(280, C.ink, C.bone, 'Adsum horizontal lockup'), 'Horizontal · on Teal', 'Campaigns and stickers. The dot turns bone.', false),
      ]) + row(32, [
        lk('#FFFFFF', L.lockupVSvg(190, C.ink, C.tealD, 'Adsum stacked lockup'), 'Stacked · on light', 'Square spaces, covers and merch.', false, '#D5DEE6'),
        lk(C.night, L.lockupVSvg(190, C.bone, C.signal, 'Adsum stacked lockup'), 'Stacked · on dark', 'Posters, slides and the installer.', true),
        lk(C.sand, L.wordmarkSvg(300, C.ink, C.tealD, 'Adsum wordmark'), 'Wordmark only', 'Where the mark already appears nearby.', false),
      ], 'margin-top:32px;')) +
    abs(80, 870, 1280, 270,
      row(32, [
        `<div style="width:405px;height:270px;box-sizing:border-box;border-radius:24px;background:#FFFFFF;border:1px solid #D5DEE6;padding:22px;display:flex;flex-direction:column;align-items:center">${clearFig}<div style="align-self:flex-start;margin-top:12px;font-family:${F.d};font-weight:600;font-size:15px;color:${C.ink}">Clear space</div><div style="align-self:flex-start;font-size:13px;line-height:1.45;color:${C.slate};margin-top:3px">Keep one mark-width free on every side.</div></div>`,
        `<div style="width:405px;height:270px;box-sizing:border-box;border-radius:24px;background:#FFFFFF;border:1px solid #D5DEE6;padding:22px;display:flex;flex-direction:column"><div style="flex:1;display:flex;align-items:flex-end;gap:28px;padding-bottom:6px">${L.markSvg(16, C.ink, C.tealD)}${L.markSvg(24, C.ink, C.tealD)}${L.markSvg(32, C.ink, C.tealD)}${L.lockupHSvg(96, C.ink, C.tealD)}${L.lockupHSvg(160, C.ink, C.tealD)}</div><div style="margin-top:12px;font-family:${F.d};font-weight:600;font-size:15px;color:${C.ink}">Minimum size</div><div style="font-size:13px;line-height:1.45;color:${C.slate};margin-top:3px">Mark 16 px. Horizontal lockup 96 px wide. Below that use the mark alone.</div></div>`,
        `<div style="width:405px;height:270px;box-sizing:border-box;border-radius:24px;background:${C.ink};padding:24px;display:flex;flex-direction:column;justify-content:space-between"><div style="font-family:${F.d};font-weight:600;font-size:15px;color:${C.bone}">Please don’t</div><ul style="margin:0;padding-left:18px;font-size:14px;line-height:1.75;color:${C.mist}"><li>Stretch, rotate or outline it</li><li>Recolour outside the palette</li><li>Add shadows to the flat versions</li><li>Put it on a busy photo with no plate</li><li>Retype “adsum” in another font</li></ul><div style="font-size:13px;line-height:1.45;color:${C.mist}">The 3D versions are for icons and hero art only.</div></div>`,
      ]));
  boards['Logos.dc.html'] = page('Adsum: logo suite', w, h, C.bone, body);
}

// ------------------------------------------------------------------ 03 flat app icons
{
  const w = 1440, h = 880;
  const tile = (k, t, c, sz = 220) => `<div style="width:${sz}px"><div style="width:${sz}px;height:${sz}px">${L.flatTile(sz, k, 'round')}</div><div style="margin-top:14px;font-family:${F.d};font-weight:600;font-size:15px;color:${C.ink}">${t}</div><div style="font-size:13px;line-height:1.45;color:${C.slate};margin-top:3px">${c}</div></div>`;
  const mask = (s, t, c) => `<div style="width:160px"><div style="width:160px;height:160px">${L.flatTile(160, 'ink', s)}</div><div style="margin-top:12px;font-family:${F.d};font-weight:600;font-size:15px;color:${C.ink}">${t}</div><div style="font-size:13px;line-height:1.45;color:${C.slate};margin-top:3px">${c}</div></div>`;
  const ladder = [128, 64, 48, 32, 24, 16].map((s) => `<div style="display:flex;flex-direction:column;align-items:center;gap:8px;justify-content:flex-end"><div style="width:${s}px;height:${s}px">${L.flatTile(s, 'ink', 'round')}</div><div style="font-size:12px;color:${C.slate}">${s}</div></div>`).join('');
  boards['Icons.dc.html'] = page('Adsum: flat app icons', w, h, C.bone,
    head('App icons · flat', 'Four colourways of the same tile. Ink is the primary app icon; the others are for light surfaces, campaigns and store art.', false) +
    abs(80, 200, 1280, 330, row(40, [
      tile('ink', 'Ink · primary', 'Taskbar, installer, store listing.'),
      tile('bone', 'Bone', 'Light docs and slides.'),
      tile('signal', 'Teal', 'Campaign and sticker use.'),
      tile('dusk', 'Dusk', 'Ink with a teal glow. Splash and hero.'),
    ], 'align-items:flex-start;')) +
    abs(80, 580, 640, 260, `${lab('Platform shapes', false)}<div style="margin-top:20px">${row(40, [mask('round', 'Rounded square', 'Windows, web, Teams.'), mask('squircle', 'Squircle', 'macOS, iOS.'), mask('circle', 'Circle', 'Avatars, Android.')], 'align-items:flex-start;')}</div>`) +
    abs(800, 580, 560, 260, `${lab('Size ladder', false)}<div style="margin-top:20px;display:flex;gap:26px;align-items:flex-end;height:160px">${ladder}</div><div style="margin-top:14px;font-size:13px;line-height:1.45;color:${C.slate};max-width:520px">Below 32 px, switch to the tray and favicon set in sheet 08.</div>`));
}

// ------------------------------------------------------------------ 04 3D
{
  const w = 1440, h = 1060;
  const bg = `radial-gradient(ellipse at 28% 18%,#1B2132 0%,${C.ink} 60%)`;
  const cap = (t, c) => `<div style="margin-top:6px;font-family:${F.d};font-weight:600;font-size:15px;color:${C.bone}">${t}</div><div style="font-size:13px;line-height:1.45;color:${C.mist};margin-top:3px;max-width:380px">${c}</div>`;
  boards['ThreeD.dc.html'] = page('Adsum: 3D and glass', w, h, bg,
    head('3D and glass', 'Hero art for the website, the installer, store listings and launch posts. Never inside the product UI, where the flat set is used.', true) +
    abs(80, 210, 520, 470, `<div style="width:420px;height:420px">${L.glassOrb(420, 'Adsum glass orb')}</div>${cap('Glass orb', 'The assistant itself: a dark sphere with the mark inside and the dot as the only light.')}`) +
    abs(700, 210, 660, 470, `<div style="display:flex;gap:40px;align-items:flex-start"><div><div style="width:330px;height:330px">${L.extrudedMark(330, 'Adsum extruded mark')}</div>${cap('Extruded mark', 'Solid letterform for slides, banners and 3D scenes.')}</div><div style="width:260px;padding-top:24px"><div style="font-size:14px;line-height:1.6;color:${C.mist}">Lighting rules<br><span style="color:${C.bone}">Key light top-left. Teal bounce from below. The dot is always the brightest point.</span></div></div></div>`) +
    abs(80, 740, 1280, 280, `<div style="display:flex;gap:64px;align-items:flex-end">${[['ink', 'Gloss tile · Ink', 'Premium app icon for store art.'], ['signal', 'Gloss tile · Teal', 'Brand-colour variant for launch posts.'], ['bone', 'Gloss tile · Bone', 'Light backgrounds and slides.']].map(([k, t, c]) => `<div style="width:260px"><div style="width:200px;height:200px">${L.glossTile(200, k, 'Adsum 3D tile')}</div>${cap(t, c)}</div>`).join('')}</div>`));
}

// ------------------------------------------------------------------ 05 orb + senses
{
  const w = 1440, h = 990;
  const state = (k, t, c) => card({ w: 232, h: 290, bg: C.night, dark: true, inner: `<div style="width:170px;height:170px">${L.orbState(k, 170)}</div>`, title: t, cap: c });
  const sBtn = (kind, on, col) => `<button type="button" aria-label="${kind}" style="width:46px;height:46px;border-radius:14px;border:1px solid ${on ? col : '#2F4C61'};background:${on ? col + '26' : 'transparent'};color:${on ? col : C.mist};display:flex;align-items:center;justify-content:center;padding:0">${L.senseIcon(kind, 22)}</button>`;
  const pill = (col, t) => `<div style="display:inline-flex;align-items:center;gap:8px;height:30px;padding:0 14px 0 10px;border-radius:15px;background:#1F3D52;color:${C.bone};font-size:13px;font-weight:500"><span style="width:8px;height:8px;border-radius:4px;background:${col}"></span>${t}</div>`;
  const panel = `<div style="width:760px;height:380px;box-sizing:border-box;border-radius:28px;background:${C.night};border:1px solid #27455A;padding:20px;display:flex;flex-direction:column">
    <div style="display:flex;align-items:center;gap:14px">${L.orbState('idle', 54)}${L.wordmarkSvg(92, C.bone, C.signal, 'Adsum')}<div style="flex:1"></div>${sBtn('mic', true, C.pulse)}${sBtn('audio', true, C.pulse)}${sBtn('screen', true, C.ember)}${sBtn('camera', false, C.ember)}${sBtn('media', false, C.ember)}</div>
    <div style="margin-top:18px;display:flex;gap:10px">${pill(C.pulse, 'Listening')}${pill(C.ember, 'Seeing screen')}</div>
    <div style="margin-top:16px;display:flex;flex-direction:column;gap:12px;flex:1">
      <div style="align-self:flex-end;max-width:420px;padding:12px 16px;border-radius:18px 18px 4px 18px;background:#2A4A60;color:${C.bone};font-size:15px;line-height:1.45">What did they just say about the delivery timeline?</div>
      <div style="align-self:flex-start;max-width:520px;padding:12px 16px;border-radius:18px 18px 18px 4px;background:#1F3D52;color:#D5E2EA;font-size:15px;line-height:1.5">[Answer drawn from the last few minutes of meeting audio appears here.]</div>
    </div>
    <div style="height:48px;border-radius:24px;border:1px solid #2F4C61;display:flex;align-items:center;padding:0 20px;color:${C.mist};font-size:14px">Ask anything, or hold Ctrl + Space to speak</div>
  </div>`;
  const icons = [['mic', 'Microphone'], ['audio', 'System audio'], ['screen', 'Screen'], ['camera', 'Camera'], ['media', 'Photos and video']].map(([k, t]) => `<div style="display:flex;flex-direction:column;align-items:center;gap:10px;width:100px"><div style="width:64px;height:64px;border-radius:18px;background:#1F3D52;color:${C.bone};display:flex;align-items:center;justify-content:center">${L.senseIcon(k, 30)}</div><div style="font-size:13px;line-height:1.3;color:${C.mist};text-align:center">${t}</div></div>`).join('');
  boards['Orb.dc.html'] = page('Adsum: floating orb and senses', w, h, C.ink,
    head('The floating orb and its senses', 'The orb is the product’s face. It is always visible, and every sensor that is on is shown on it. There are no hidden states.', true) +
    abs(80, 210, 1280, 290, row(32, [
      state('idle', 'Idle', 'Running. Every sensor is off.'),
      state('ears', 'Listening', 'Mic and system audio are on.'),
      state('eyes', 'Seeing', 'Screen capture is on.'),
      state('camera', 'Camera', 'Camera is on. A coral dot is always shown.'),
      state('full', 'Full context', 'Ears and eyes together.'),
    ].map((s) => s.replace('width:232px', 'width:232px')))) +
    abs(80, 560, 760, 380, panel) +
    abs(900, 560, 460, 380, `${lab('Sense icon set', true)}<div style="margin-top:18px;display:flex;flex-wrap:wrap;gap:22px 12px;width:460px">${icons}</div><div style="margin-top:26px;font-size:14px;line-height:1.6;color:${C.mist}"><span style="color:${C.pulse}">Teal</span> marks ears and the assistant itself. <span style="color:${C.ember}">Coral</span> marks eyes and is the camera warning.</div>`));
}

// ------------------------------------------------------------------ 06 colour + type
{
  const w = 1440, h = 820;
  const sw = (hex, name, role, dark) => `<div style="width:176px;height:236px;box-sizing:border-box;border-radius:22px;background:${hex};${hex === C.bone ? 'border:1px solid #D5DEE6;' : ''}padding:18px;display:flex;flex-direction:column;justify-content:flex-end;color:${dark ? C.bone : C.ink}"><div style="font-family:${F.d};font-weight:600;font-size:17px">${name}</div><div style="font-size:12px;line-height:1.4;margin-top:3px;opacity:.9">${role}</div><div style="font-size:13px;font-weight:600;margin-top:8px;letter-spacing:.04em">${hex.toUpperCase()}</div></div>`;
  boards['System.dc.html'] = page('Adsum: colour and type', w, h, C.bone,
    head('Colour and type', 'Deep navy and teal lead, coral is a small accent. The aqua dot is the signature mark.', false) +
    abs(80, 210, 1280, 240, row(16, [
      sw(C.ink, 'Ink', 'Deepest midnight. App chrome.', true), sw(C.navy, 'Navy', 'Raised surfaces and cards.', true), sw(C.bone, 'Bone', 'Cool white. Light surfaces.', false), sw(C.signal, 'Teal', 'The dot, links and live state.', false),
      sw(C.tealD, 'Deep Teal', 'The dot on light backgrounds.', true), sw(C.ember, 'Coral', 'Eyes, alerts, camera warning.', false), sw(C.slate, 'Slate', 'Secondary text on light.', true),
    ])) +
    abs(80, 480, 600, 340, `${lab('Gradients', false)}<div style="margin-top:16px;height:70px;border-radius:18px;background:linear-gradient(90deg,#5BE8DC,#14C8BD 55%,#0C8F8A)"></div><div style="font-size:13px;color:${C.slate};margin-top:8px">Teal: the dot, 3D lighting and glow only.</div><div style="margin-top:20px;height:70px;border-radius:18px;background:linear-gradient(180deg,#2B5470,${C.ink})"></div><div style="font-size:13px;color:${C.slate};margin-top:8px">Navy to Ink: surfaces and 3D tiles.</div><div style="margin-top:20px;font-size:14px;line-height:1.6;color:${C.slate}">Ratio: 70% Ink, Navy or Bone. 25% Teal. 5% Coral.</div>`) +
    abs(760, 480, 600, 360, `${lab('Typography', false)}<div style="margin-top:14px;font-family:${F.d};font-weight:600;font-size:44px;line-height:1.1;letter-spacing:-.01em;color:${C.ink}">Present when<br>you call.</div><div style="margin-top:8px;font-size:13px;color:${C.slate}">Sora SemiBold · headlines and UI titles</div><p style="margin:26px 0 0;font-size:17px;line-height:1.55;color:${C.ink};max-width:520px">Inter handles every other word: transcripts, settings, answers and long reading. It stays calm so the assistant can be the one that stands out.</p><div style="margin-top:8px;font-size:13px;color:${C.slate}">Inter Regular and Medium · body and interface</div>`));
}

// ------------------------------------------------------------------ 07 in use
{
  const w = 1440, h = 1290;
  const orbBg = `radial-gradient(circle at 50% 62%,rgba(20,200,189,.28),rgba(20,200,189,0) 55%),${C.ink}`;
  const splash = `<div style="width:640px;height:400px;border-radius:18px;background:${orbBg};display:flex;flex-direction:column;align-items:center;justify-content:center;gap:18px;box-shadow:0 20px 50px rgba(12,14,19,.28)">${L.glassOrb(170, 'Adsum orb')}${L.wordmarkSvg(150, C.bone, C.signal, 'Adsum')}<div style="font-size:13px;letter-spacing:.14em;text-transform:uppercase;color:${C.mist}">Present when you call</div></div>`;
  const banner = `<div style="transform:scale(.875);transform-origin:left top;width:640px;height:213px;border-radius:14px;background:radial-gradient(circle at 18% 50%,rgba(20,200,189,.3),rgba(20,200,189,0) 45%),${C.ink};position:relative;overflow:hidden"><svg xmlns="http://www.w3.org/2000/svg" width="640" height="213" viewBox="0 0 640 213" style="position:absolute;left:0;top:0" aria-hidden="true">${[60, 100, 140, 180, 230].map((r, i) => `<circle cx="116" cy="106" r="${r}" fill="none" stroke="${C.signal}" stroke-opacity="${(0.22 - i * 0.04).toFixed(2)}" stroke-width="1.5"/>`).join('')}</svg><div style="position:absolute;left:64px;top:56px">${L.markSvg(100, C.bone, C.signal)}</div><div style="position:absolute;left:230px;top:66px">${L.wordmarkSvg(250, C.bone, C.signal)}<div style="margin-top:12px;font-size:15px;color:${C.mist}">Present when you call.</div></div></div>`;
  const avatar = (k) => `<div style="width:96px;height:96px">${L.flatTile(96, k, 'circle')}</div>`;
  const cardFront = `<div style="width:350px;height:200px;border-radius:10px;background:${C.ink};display:flex;align-items:center;justify-content:center;box-shadow:0 10px 26px rgba(12,14,19,.25)">${L.lockupVSvg(150, C.bone, C.signal)}</div>`;
  const cardBack = `<div style="width:350px;height:200px;box-sizing:border-box;border-radius:10px;background:#FFFFFF;border:1px solid #D5DEE6;padding:24px;display:flex;flex-direction:column;justify-content:space-between;box-shadow:0 10px 26px rgba(12,14,19,.12)"><div>${L.markSvg(30, C.ink, C.tealD)}</div><div><div style="font-family:${F.d};font-weight:600;font-size:16px;color:${C.ink}">[Your name]</div><div style="font-size:13px;color:${C.slate};margin-top:2px">[Role]</div><div style="font-size:13px;color:${C.slate};margin-top:10px">[email] · [phone]</div></div></div>`;
  const sig = `<div style="width:540px;height:200px;box-sizing:border-box;border-radius:14px;background:#FFFFFF;border:1px solid #D5DEE6;padding:26px;display:flex;flex-direction:column;justify-content:center"><div style="font-size:14px;color:${C.slate}">Best,</div><div style="margin-top:12px;font-family:${F.d};font-weight:600;font-size:16px;color:${C.ink}">[Your name]</div><div style="font-size:13px;color:${C.slate};margin-top:2px">[Role]</div><div style="margin-top:16px;padding-top:14px;border-top:1px solid #D5DEE6;display:flex;align-items:center;gap:14px">${L.lockupHSvg(110, C.ink, C.tealD)}<span style="font-size:12px;color:${C.slate}">Present when you call.</span></div></div>`;
  const taskbar = `<div style="width:540px;height:52px;border-radius:14px;background:#12293A;display:flex;align-items:center;padding:0 18px;gap:14px;box-shadow:0 10px 26px rgba(12,14,19,.25)">${[0, 1, 2, 3].map(() => `<div style="width:26px;height:26px;border-radius:8px;background:#2A4458"></div>`).join('')}<div style="width:30px;height:30px">${L.flatTile(30, 'ink', 'round')}</div><div style="flex:1"></div>${L.trayIcon(16, '#FFFFFF', C.pulse)}<div style="width:16px;height:16px;border-radius:5px;background:#2A4458"></div><div style="width:16px;height:16px;border-radius:5px;background:#2A4458"></div></div>`;
  const readme = `<div style="box-sizing:border-box;width:1280px;height:170px;border-radius:20px;background:${C.ink};display:flex;align-items:center;padding:0 56px;gap:48px"><div style="flex:none">${L.lockupHSvg(300, C.bone, C.signal)}</div><div style="flex:1"><div style="font-family:${F.d};font-weight:600;font-size:22px;color:${C.bone}">Repository README and docs header</div><div style="font-size:15px;line-height:1.5;color:${C.mist};margin-top:6px;max-width:640px">The assistant that listens, watches and helps only when you ask.</div></div><div style="display:flex;gap:10px">${pill('Windows')}${pill('macOS')}</div></div>`;
  function pill(t) { return `<span style="height:30px;padding:0 14px;border-radius:15px;border:1px solid #3A566B;color:${C.bone};font-size:13px;font-weight:500;display:inline-flex;align-items:center">${t}</span>`; }
  const sec = (t, inner, mt = 0) => `<div style="margin-top:${mt}px">${lab(t, false)}<div style="margin-top:14px">${inner}</div></div>`;
  boards['Uses.dc.html'] = page('Adsum: brand in use', w, h, C.sand,
    head('The brand in use', 'The same mark and the same ink-and-bone rule carried across the places people will actually meet it.', false) +
    abs(80, 210, 640, 460, sec('Splash and installer', splash)) +
    abs(800, 210, 560, 460, sec('Social banner and avatars', `<div style="width:560px;height:187px">${banner}</div>`) + sec('Avatar set', `<div style="display:flex;gap:20px">${avatar('ink')}${avatar('bone')}${avatar('signal')}${avatar('dusk')}</div>`, 26)) +
    abs(80, 720, 740, 270, sec('Business card', `<div style="display:flex;gap:24px">${cardFront}${cardBack}</div>`)) +
    abs(870, 720, 490, 270, sec('Taskbar and tray', taskbar) + sec('Email signature', '', 18).replace('<div style="margin-top:14px"></div>', '')) +
    abs(80, 1050, 1280, 230, sec('Repository header', readme)));
  // email signature is placed by itself to avoid cramped stacking
  boards['Uses.dc.html'] = boards['Uses.dc.html'].replace(
    abs(870, 720, 490, 270, sec('Taskbar and tray', taskbar) + sec('Email signature', '', 18).replace('<div style="margin-top:14px"></div>', '')),
    abs(870, 720, 490, 100, sec('Taskbar and tray', `<div style="transform:scale(.9);transform-origin:left top">${taskbar}</div>`)) +
    abs(870, 840, 490, 190, `<div style="transform:scale(.9);transform-origin:left top">${sig}</div>`));
}

// ------------------------------------------------------------------ 08 small + mono
{
  const w = 1440, h = 800;
  const tab = `<div style="width:300px;height:40px;border-radius:10px 10px 0 0;background:#FFFFFF;display:flex;align-items:center;gap:10px;padding:0 14px;box-sizing:border-box;border:1px solid #D5DEE6;border-bottom:none"><div style="width:16px;height:16px;display:flex">${L.favicon(16)}</div><span style="font-size:13px;color:${C.ink};font-weight:500">Adsum</span></div>`;
  const favRow = `<div style="display:flex;gap:26px;align-items:flex-end;margin-top:26px">${[16, 32, 48, 64].map((s) => `<div style="display:flex;flex-direction:column;align-items:center;gap:8px"><div style="width:${s}px;height:${s}px;display:flex">${L.favicon(s)}</div><span style="font-size:12px;color:${C.slate}">${s}</span></div>`).join('')}</div>`;
  const trayCell = (bg, fg, dotc, op, t, ring) => `<div style="display:flex;align-items:center;gap:18px"><div style="width:84px;height:84px;border-radius:14px;background:${bg};display:flex;align-items:center;justify-content:center">${L.trayIcon(16, fg, dotc, op, 'Adsum tray icon', ring)}</div><div style="width:84px;height:84px;border-radius:14px;background:${bg};display:flex;align-items:center;justify-content:center">${L.trayIcon(64, fg, dotc, op, 'Adsum tray icon', ring)}</div><div style="font-size:13px;color:${C.slate};width:120px;line-height:1.35">${t}</div></div>`;
  const mono = (bg, fg, dc, t) => `<div style="width:120px"><div style="width:120px;height:120px;border-radius:20px;background:${bg};display:flex;align-items:center;justify-content:center">${L.markSvg(64, fg, dc)}</div><div style="font-size:12px;color:${C.slate};margin-top:8px;line-height:1.35">${t}</div></div>`;
  const box = (t, inner) => `<div style="width:405px;height:560px;box-sizing:border-box;border-radius:24px;background:#FFFFFF;border:1px solid #D5DEE6;padding:26px">${lab(t, false)}<div style="margin-top:20px">${inner}</div></div>`;
  boards['Small.dc.html'] = page('Adsum: small sizes and one-colour', w, h, C.bone,
    head('Small sizes and one-colour', 'At 16 px the mark is just the A and the dot. The tray icon changes only its dot to show what is on.', false) +
    abs(80, 190, 1280, 560, row(32, [
      box('Favicon', `${tab}<div style="border-top:1px solid #D5DEE6"></div>${favRow}<p style="margin:26px 0 0;font-size:14px;line-height:1.55;color:${C.slate}">The favicon uses a thicker stroke than the app icon so it holds at 16 px.</p>`),
      box('Tray states', `<div style="display:flex;flex-direction:column;gap:14px">${trayCell('#12293A', '#FFFFFF', '#FFFFFF', 0.4, 'Idle · dark taskbar')}${trayCell('#12293A', '#FFFFFF', C.pulse, 1, 'Listening · aqua dot')}${trayCell('#12293A', '#FFFFFF', C.ember, 1, 'Seeing · coral dot')}${trayCell('#12293A', '#FFFFFF', C.signal, 1, 'Full context · aqua dot, coral ring', C.ember)}${trayCell('#E3ECF0', C.ink, C.ink, 0.4, 'Idle · light taskbar')}</div>`),
      box('One-colour', `<div style="display:flex;flex-wrap:wrap;gap:22px">${mono('#FFFFFF', C.ink, C.ink, 'Ink on white, for fax, stamps and print.')}${mono(C.ink, C.bone, C.bone, 'Bone on ink, for foil and emboss.')}${mono(C.signal, C.ink, C.ink, 'Ink on Teal.')}${mono(C.sand, C.slate, C.slate, 'Slate, for watermarks.')}</div><p style="margin:26px 0 0;font-size:14px;line-height:1.55;color:${C.slate}">In one colour the dot keeps its size. Never delete it: without the dot it is just a caret.</p>`),
    ])));
}

// ------------------------------------------------------------------ canvas index
const order = [
  ['Brand.dc.html', 1440, 860, '01 · Idea and primary logo'],
  ['Logos.dc.html', 1440, 1200, '02 · Logo suite'],
  ['Icons.dc.html', 1440, 880, '03 · App icons, flat'],
  ['ThreeD.dc.html', 1440, 1060, '04 · 3D and glass'],
  ['Orb.dc.html', 1440, 990, '05 · Floating orb and senses'],
  ['System.dc.html', 1440, 820, '06 · Colour and type'],
  ['Uses.dc.html', 1440, 1290, '07 · In use'],
  ['Small.dc.html', 1440, 800, '08 · Small sizes and one-colour'],
];
const bd = {};
let y = 0;
// two columns of boards
const colX = [0, 1520];
const colY = [0, 0];
order.forEach(([f, w, h, t], i) => {
  const c = i % 2;
  bd[f] = { x: colX[c], y: colY[c], w, h, title: t };
  colY[c] += h + 120;
});
const canvas = {
  v: 3,
  createdOnFiles: { v: 1, at: new Date().toISOString().replace(/\.\d+Z$/, 'Z') },
  title: 'Adsum — Brand & Logo System',
  launch: { view: 'canvas' },
  pages: [],
  boards: bd,
  order: order.map((o) => o[0]),
  notes: {},
  designSystems: [],
};
fs.writeFileSync(PROJ + '/canvas.json', JSON.stringify(canvas, null, 1));
for (const [f, html] of Object.entries(boards)) fs.writeFileSync(`${PROJ}/${f}`, html);

// brand README for the repo
fs.writeFileSync(BRAND + '/README.md', `# Adsum brand assets

SVG masters live in \`svg/\`. Colours: Ink #0A1E2C, Navy #16344A, Bone #F4F8FA, Aqua/Teal #14C8BD, Deep Teal #0C9189 (dot on light), Coral #FF8559, Slate #3F5B72.

- \`mark-*\`: the A with a dot (colour, mono)
- \`wordmark-*\`, \`lockup-*\`: logo lockups, on light, dark and Signal
- \`icon-flat-*\`: app icon tiles in rounded, squircle and circle masks
- \`icon-3d-*\`, \`mark-3d-extruded\`: hero art, not for use inside the product UI
- \`orb-*\`: the floating orb and its five states
- \`tray-*\`, \`favicon\`: small-size set
- \`sense-*\`: microphone, system audio, screen, camera, photos and video

The wordmark is drawn as paths, so it needs no font. Full guidance is in the brand canvas.
`);
console.log('files', Object.keys(out).length, 'boards', Object.keys(boards).length);
