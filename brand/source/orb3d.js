// Adsum floating orb (3D glass). Renders base sprites for runtime composition + a contact sheet.
// Canvas is 288 units = 72 logical px. Sphere centre (144,138) r 98 -> ~49 logical px; padding holds shadow and overlay arcs.
const fs = require('fs');
const path = require('path');
const sharp = require('sharp');
const L = require('./lib.js');
const { C } = L;
const ARCH = 'M22 80 L50 18 L78 80';
const OUT = path.resolve(__dirname, '..');
const RT = path.resolve(__dirname, '../../app/src-tauri/assets/orb3d');
const CX = 144, CY = 138, R = 98;

const V = {
  // A: deep navy glass, teal underglow
  a: { top: '#46708A', mid: '#1B3F58', low: '#0A1E2C', edge: '#040D14', glow: C.signal, glowO: 0.55, spec: 0.7, rimA: 0.8 },
  // B: lighter teal-leaning glass, brighter on dark wallpapers
  b: { top: '#4F9AA6', mid: '#1D5F73', low: '#0B2D40', edge: '#051722', glow: C.pulse, glowO: 0.6, spec: 0.8, rimA: 0.9 },
  // C: obsidian ink, strong rim light, restrained glow
  c: { top: '#33556B', mid: '#12293A', low: '#060F17', edge: '#02070B', glow: C.signal, glowO: 0.4, spec: 0.6, rimA: 1.0 },
};

function baseSvg(k, px) {
  const v = V[k], u = (s) => `${k}${s}`;
  const inner = `<defs>
  <radialGradient id="${u('b')}" cx=".34" cy=".24" r=".95"><stop offset="0" stop-color="${v.top}"/><stop offset=".38" stop-color="${v.mid}"/><stop offset=".78" stop-color="${v.low}"/><stop offset="1" stop-color="${v.edge}"/></radialGradient>
  <linearGradient id="${u('r')}" x1=".15" y1="0" x2=".85" y2="1"><stop offset="0" stop-color="#fff" stop-opacity="${v.rimA}"/><stop offset=".42" stop-color="#fff" stop-opacity=".05"/><stop offset=".7" stop-color="${v.glow}" stop-opacity=".25"/><stop offset="1" stop-color="${v.glow}" stop-opacity=".95"/></linearGradient>
  <radialGradient id="${u('s')}" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="#fff" stop-opacity="${v.spec}"/><stop offset=".6" stop-color="#fff" stop-opacity=".15"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></radialGradient>
  <radialGradient id="${u('g')}" cx=".5" cy="1" r=".75"><stop offset="0" stop-color="${v.glow}" stop-opacity="${v.glowO}"/><stop offset=".55" stop-color="${v.glow}" stop-opacity=".12"/><stop offset="1" stop-color="${v.glow}" stop-opacity="0"/></radialGradient>
  <linearGradient id="${u('w')}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#FFFFFF"/><stop offset="1" stop-color="#BFD3DE"/></linearGradient>
  <radialGradient id="${u('d')}" cx=".38" cy=".32" r=".7"><stop offset="0" stop-color="#E9FFFC"/><stop offset=".4" stop-color="${C.pulse}"/><stop offset="1" stop-color="${C.tealD}"/></radialGradient>
  <radialGradient id="${u('h')}" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="${C.signal}" stop-opacity=".8"/><stop offset="1" stop-color="${C.signal}" stop-opacity="0"/></radialGradient>
  <filter id="${u('f')}" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="3.2"/></filter>
  <filter id="${u('bl')}" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="10"/></filter>
  <clipPath id="${u('c')}"><circle cx="${CX}" cy="${CY}" r="${R}"/></clipPath>
</defs>
<ellipse cx="${CX}" cy="${CY + R + 14}" rx="64" ry="9" fill="#000" opacity=".5" filter="url(#${u('bl')})"/>
<circle cx="${CX}" cy="${CY}" r="${R + 2.4}" fill="none" stroke="#02080C" stroke-opacity=".6" stroke-width="3.6"/>
<circle cx="${CX}" cy="${CY}" r="${R}" fill="url(#${u('b')})"/>
<g clip-path="url(#${u('c')})"><ellipse cx="${CX}" cy="${CY + R - 6}" rx="${R * 0.95}" ry="46" fill="url(#${u('g')})"/></g>
<circle cx="${CX}" cy="${CY}" r="${R - 1.8}" fill="none" stroke="url(#${u('r')})" stroke-width="3.4"/>
<ellipse cx="${CX - 36}" cy="${CY - 58}" rx="46" ry="22" transform="rotate(-30 ${CX - 36} ${CY - 58})" fill="url(#${u('s')})"/>
<g transform="translate(${CX} ${CY + 2}) scale(1.24) translate(-50 -49)">
  <path d="${ARCH}" fill="none" stroke="#000" stroke-opacity=".55" stroke-width="12" stroke-linecap="round" stroke-linejoin="round" transform="translate(1.2 3.4)" filter="url(#${u('f')})"/>
  <path d="${ARCH}" fill="none" stroke="url(#${u('w')})" stroke-width="11" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M22 80 L50 18" fill="none" stroke="#fff" stroke-opacity=".85" stroke-width="2.6" stroke-linecap="round" transform="translate(-1.6 .6)"/>
  <circle cx="50" cy="63" r="22" fill="url(#${u('h')})"/>
  <circle cx="50" cy="63" r="8.6" fill="url(#${u('d')})"/>
  <ellipse cx="47.5" cy="60" rx="2.6" ry="1.8" fill="#fff" opacity=".85"/>
</g>`;
  return L.svg(px, px, '0 0 288 288', inner, 'Adsum orb');
}

const R3 = (svg, px) =>
  sharp(Buffer.from(svg), { density: Math.round((72 * 4 * px) / 288) }).resize(px, px).png({ compressionLevel: 9, effort: 10 });

(async () => {
  fs.mkdirSync(`${OUT}/png/orb3d`, { recursive: true });
  fs.mkdirSync(RT, { recursive: true });
  const pick = process.env.PICK || 'a';
  for (const k of Object.keys(V)) {
    for (const s of [1, 2, 4]) await R3(baseSvg(k, 288), 72 * s).toFile(`${OUT}/png/orb3d/orb3d-${k}-${72 * s}.png`);
  }
  for (const s of [1, 1.5, 2, 3]) {
    const px = Math.round(72 * s);
    await R3(baseSvg(pick, 288), px).toFile(`${RT}/orb-${px}.png`);
  }
  // contact sheet: variants (1x and 2x) on light, dark, mid, pale-green backgrounds
  const bgs = ['#F4F8FA', '#0B0F14', '#5A6B7A', '#C9D6D2'];
  const cw = 3 * 260, ch = bgs.length * 160;
  const comps = [];
  for (let bi = 0; bi < bgs.length; bi++) {
    let x = 0;
    for (const k of Object.keys(V)) {
      comps.push({ input: await sharp({ create: { width: 260, height: 160, channels: 4, background: bgs[bi] } }).png().toBuffer(), left: x, top: bi * 160 });
      comps.push({ input: await R3(baseSvg(k, 288), 72).toBuffer(), left: x + 14, top: bi * 160 + 44 });
      comps.push({ input: await R3(baseSvg(k, 288), 144).toBuffer(), left: x + 100, top: bi * 160 + 8 });
      x += 260;
    }
  }
  await sharp({ create: { width: cw, height: ch, channels: 4, background: '#fff' } }).composite(comps).png().toFile(`${OUT}/png/orb3d/contact-sheet.png`);
  console.log('orb3d done', pick);
})();
