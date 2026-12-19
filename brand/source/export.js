const fs = require('fs');
const sharp = require('sharp');
const _p = require('png-to-ico');
const pngToIco = _p.default || _p;
const L = require('./lib.js');
const { C } = L;

const OUT = require('path').resolve(__dirname, '..');
for (const d of ['png/app-icon', 'png/app-icon-3d', 'png/orb', 'png/logo', 'png/web', 'png/tray', 'ico']) fs.mkdirSync(`${OUT}/${d}`, { recursive: true });

const render = (svg, size, file) =>
  sharp(Buffer.from(svg), { density: 384 }).resize(size, size, { fit: 'contain', background: { r: 0, g: 0, b: 0, alpha: 0 } }).png().toFile(file);
const renderW = (svg, width, file) =>
  sharp(Buffer.from(svg), { density: 384 }).resize({ width }).png().toFile(file);
const buf = (svg, size) =>
  sharp(Buffer.from(svg), { density: 384 }).resize(size, size).png().toBuffer();

(async () => {
  const jobs = [];
  const S = [16, 24, 32, 48, 64, 96, 128, 180, 192, 256, 384, 512, 1024];

  // flat app icons (ink primary in three masks, plus colourways)
  for (const kind of ['ink', 'bone', 'signal', 'dusk']) {
    const name = kind === 'signal' ? 'teal' : kind;
    for (const shape of ['round', 'squircle', 'circle']) {
      const svg = L.flatTile(1024, kind, shape);
      const sizes = kind === 'ink' ? S : [64, 128, 256, 512, 1024];
      for (const s of sizes) jobs.push(render(svg, s, `${OUT}/png/app-icon/adsum-${name}-${shape === 'round' ? 'rounded' : shape}-${s}.png`));
    }
  }
  // 3D icons
  const d3 = { 'glass-orb': L.glassOrb(1024), 'tile-ink': L.glossTile(1024, 'ink'), 'tile-teal': L.glossTile(1024, 'signal'), 'tile-bone': L.glossTile(1024, 'bone'), 'mark-extruded': L.extrudedMark(1024) };
  for (const [n, svg] of Object.entries(d3)) for (const s of [256, 512, 1024, 2048]) jobs.push(render(svg, s, `${OUT}/png/app-icon-3d/adsum-3d-${n}-${s}.png`));
  // orb states
  for (const st of ['idle', 'ears', 'eyes', 'camera', 'full']) for (const s of [64, 128, 256, 512]) jobs.push(render(L.orbState(st, 512), s, `${OUT}/png/orb/adsum-orb-${st}-${s}.png`));
  // logos (transparent background)
  const logos = {
    'lockup-horizontal-on-light': L.lockupHSvg(1167, C.ink, C.tealD),
    'lockup-horizontal-on-dark': L.lockupHSvg(1167, C.bone, C.signal),
    'lockup-horizontal-on-teal': L.lockupHSvg(1167, C.ink, C.bone),
    'lockup-stacked-on-light': L.lockupVSvg(870, C.ink, C.tealD),
    'lockup-stacked-on-dark': L.lockupVSvg(870, C.bone, C.signal),
    'wordmark-on-light': L.wordmarkSvg(870, C.ink, C.tealD),
    'wordmark-on-dark': L.wordmarkSvg(870, C.bone, C.signal),
  };
  for (const [n, svg] of Object.entries(logos)) for (const w of [600, 1200, 2400]) jobs.push(renderW(svg, w, `${OUT}/png/logo/adsum-${n}-${w}w.png`));
  const marks = { 'mark-on-light': L.markSvg(512, C.ink, C.tealD), 'mark-on-dark': L.markSvg(512, C.bone, C.signal), 'mark-mono-ink': L.markSvg(512, C.ink, C.ink), 'mark-mono-white': L.markSvg(512, '#FFFFFF', '#FFFFFF') };
  for (const [n, svg] of Object.entries(marks)) for (const s of [128, 512, 1024]) jobs.push(render(svg, s, `${OUT}/png/logo/adsum-${n}-${s}.png`));

  // web: favicon + store sizes
  const fav = L.favicon(512);
  for (const s of [16, 32, 48, 64, 180, 192, 512]) jobs.push(render(fav, s, `${OUT}/png/web/${s === 180 ? 'apple-touch-icon-180' : s === 192 ? 'android-chrome-192' : s === 512 ? 'android-chrome-512' : 'favicon-' + s}.png`));

  // tray icons: states x taskbar theme, at standard Windows/macOS sizes
  const states = { idle: [null, 0.4], listening: [C.pulse, 1], seeing: [C.ember, 1], full: [C.signal, 1, C.ember] };
  const themes = { 'dark-taskbar': '#FFFFFF', 'light-taskbar': C.ink };
  for (const [tn, fg] of Object.entries(themes)) for (const [sn, [dc, op, ring]] of Object.entries(states)) {
    const dot = dc || fg;
    const dotUse = tn === 'light-taskbar' && dc === C.pulse ? C.tealD : tn === 'light-taskbar' && dc === C.signal ? C.tealD : dot;
    const svg = L.trayIcon(256, fg, dotUse, op, 'Adsum tray icon', ring);
    for (const s of [16, 20, 24, 32, 48]) jobs.push(render(svg, s, `${OUT}/png/tray/adsum-tray-${sn}-${tn}-${s}.png`));
  }
  await Promise.all(jobs);

  // ICO files
  const icoSizes = [16, 24, 32, 48, 64, 128, 256];
  const appBufs = [];
  for (const s of icoSizes) appBufs.push(await buf(s <= 32 ? L.favicon(512) : L.flatTile(1024, 'ink', 'round'), s)); // heavier favicon strokes at tiny sizes
  fs.writeFileSync(`${OUT}/ico/adsum-app.ico`, await pngToIco(appBufs));
  const favBufs = [];
  for (const s of [16, 32, 48]) favBufs.push(await buf(fav, s));
  fs.writeFileSync(`${OUT}/ico/favicon.ico`, await pngToIco(favBufs));
  for (const [tn, fg] of Object.entries(themes)) for (const [sn, [dc, op, ring]] of Object.entries(states)) {
    const dot = dc || fg;
    const dotUse = tn === 'light-taskbar' && (dc === C.pulse || dc === C.signal) ? C.tealD : dot;
    const svg = L.trayIcon(256, fg, dotUse, op, 'Adsum tray icon', ring);
    const bs = [];
    for (const s of [16, 20, 24, 32, 48]) bs.push(await buf(svg, s));
    fs.writeFileSync(`${OUT}/ico/adsum-tray-${sn}-${tn}.ico`, await pngToIco(bs));
  }
  fs.writeFileSync(`${OUT}/favicon.svg`, L.favicon(64));
  console.log('done');
})().catch((e) => { console.error(e); process.exit(1); });
