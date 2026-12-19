// Adsum brand geometry. Everything is plain SVG strings so it can be exported and inlined.
// Palette: navy, teal, coral, tuned for a live, luminous product
const C = {
  ink: '#0A1E2C', navy: '#16344A', night: '#16344A', bone: '#F4F8FA', sand: '#E3ECF0',
  signal: '#14C8BD', tealD: '#0C9189', ember: '#FF8559', pulse: '#5BE8DC', slate: '#3F5B72', mist: '#9DB6C6', peach: '#F7D8C6',
};
let _u = 0;
const uid = (p) => `${p}${++_u}`;

const mixHex = (a, b, t) => {
  const pa = [1, 3, 5].map((i) => parseInt(a.slice(i, i + 2), 16));
  const pb = [1, 3, 5].map((i) => parseInt(b.slice(i, i + 2), 16));
  return '#' + pa.map((v, i) => Math.round(v + (pb[i] - v) * t).toString(16).padStart(2, '0')).join('');
};

const svg = (w, h, vb, inner, label) =>
  `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="${vb}" ${label ? `role="img" aria-label="${label}"` : 'aria-hidden="true"'}>${inner}</svg>`;

// ---------- the mark: an A with no crossbar, and a dot (100 x 100 space, bbox ~ x16.5-83.5, y12.5-85.5)
const ARCH = 'M22 80 L50 18 L78 80';
const markPaths = (fg, dot, sw = 11) =>
  `<path d="${ARCH}" fill="none" stroke="${fg}" stroke-width="${sw}" stroke-linecap="round" stroke-linejoin="round"/><circle cx="50" cy="63" r="8.5" fill="${dot}"/>`;
const MARK_VB = '12 8 76 82';
const markSvg = (size, fg, dot, label = 'Adsum mark') =>
  svg(size, Math.round((size * 82) / 76), MARK_VB, markPaths(fg, dot), label);

// ---------- the wordmark: monoline, round caps, same stroke logic as the mark (290 x 72 space)
const wmLetters = (fg, sw = 8) =>
  `<g fill="none" stroke="${fg}" stroke-width="${sw}" stroke-linecap="round" stroke-linejoin="round">` +
  // a
  `<circle cx="20" cy="50" r="16"/><path d="M36 34 V66"/>` +
  // d
  `<g transform="translate(52 0)"><circle cx="20" cy="50" r="16"/><path d="M36 10 V66"/></g>` +
  // s
  `<g transform="translate(104 0)"><path d="M29 40 C26 35 22 34 17 34 C10 34 6 38 6 42 C6 54 30 46 30 58 C30 63 25 66 18 66 C11 66 7 63 4 59"/></g>` +
  // u
  `<g transform="translate(150 0)"><path d="M4 34 V50 A16 16 0 0 0 36 50 M36 34 V66"/></g>` +
  // m
  `<g transform="translate(202 0)"><path d="M4 34 V66 M4 48 A14 14 0 0 1 32 48 V66 M32 48 A14 14 0 0 1 60 48 V66"/></g>` +
  `</g>`;
const wmPaths = (fg, dot) => wmLetters(fg) + `<circle cx="284" cy="64" r="6" fill="${dot}"/>`;
const WM_VB = '0 2 290 72';
const wordmarkSvg = (w, fg, dot, label = 'Adsum') =>
  svg(w, Math.round((w * 72) / 290), WM_VB, wmPaths(fg, dot), label);

// ---------- lockups
const lockupH = (fg, dot) =>
  `<g transform="translate(0 40) scale(1.06) translate(-16.5 -49)">${markPaths(fg, dot)}</g><g transform="translate(99 2)">${wmPaths(fg, dot)}</g>`;
const lockupHSvg = (w, fg, dot, label = 'Adsum') => svg(w, Math.round((w * 80) / 389), '0 0 389 80', lockupH(fg, dot), label);
const lockupV = (fg, dot) =>
  `<g transform="translate(70 -18.75) scale(1.5)">${markPaths(fg, dot)}</g><g transform="translate(0 140)">${wmPaths(fg, dot)}</g>`;
const lockupVSvg = (w, fg, dot, label = 'Adsum') => svg(w, Math.round((w * 214) / 290), '0 0 290 214', lockupV(fg, dot), label);

// ---------- tiles / masks (100 x 100)
const squirclePath = (() => {
  const n = 5, steps = 120, p = [];
  for (let i = 0; i < steps; i++) {
    const t = (i / steps) * 2 * Math.PI, c = Math.cos(t), s = Math.sin(t);
    const x = 50 + 50 * Math.sign(c) * Math.pow(Math.abs(c), 2 / n);
    const y = 50 + 50 * Math.sign(s) * Math.pow(Math.abs(s), 2 / n);
    p.push((i ? 'L' : 'M') + x.toFixed(2) + ' ' + y.toFixed(2));
  }
  return p.join('') + 'Z';
})();
const shapeEl = (shape, fill, extra = '') =>
  shape === 'circle' ? `<circle cx="50" cy="50" r="50" fill="${fill}" ${extra}/>`
  : shape === 'squircle' ? `<path d="${squirclePath}" fill="${fill}" ${extra}/>`
  : `<rect width="100" height="100" rx="23" fill="${fill}" ${extra}/>`;
const centered = (inner, s = 0.62) => `<g transform="translate(50 51) scale(${s}) translate(-50 -49)">${inner}</g>`;

function flatTile(size, kind, shape = 'round', label = 'Adsum app icon') {
  let defs = '', fill, fg, dot, extra = '';
  if (kind === 'ink') { fill = C.ink; fg = C.bone; dot = C.signal; }
  else if (kind === 'bone') { fill = C.bone; fg = C.ink; dot = C.tealD; extra = `stroke="#D5DEE6" stroke-width="1"`; }
  else if (kind === 'signal') { fill = C.signal; fg = C.ink; dot = C.bone; }
  else { // dusk
    const g = uid('dg'), r = uid('dr');
    defs = `<defs><linearGradient id="${g}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#1F4259"/><stop offset="1" stop-color="${C.ink}"/></linearGradient><radialGradient id="${r}" cx=".5" cy="1.05" r=".75"><stop offset="0" stop-color="${C.signal}" stop-opacity=".42"/><stop offset="1" stop-color="${C.signal}" stop-opacity="0"/></radialGradient></defs>`;
    fill = `url(#${g})`; fg = C.bone; dot = C.signal;
  }
  let body = shapeEl(shape, fill, extra);
  if (kind === 'dusk') body += shapeEl(shape, `url(#${defs.match(/radialGradient id="([^"]+)"/)[1]})`);
  return svg(size, size, '0 0 100 100', defs + body + centered(markPaths(fg, dot)), label);
}

// ---------- 3D pieces
const dotSphere = (id) =>
  `<radialGradient id="${id}" cx=".36" cy=".3" r=".8"><stop offset="0" stop-color="#EFFFFE"/><stop offset=".28" stop-color="${C.pulse}"/><stop offset=".7" stop-color="${C.signal}"/><stop offset="1" stop-color="#07706C"/></radialGradient>`;

function extruded({ layers = 16, dx = 0.9, dy = 1.15, deep = '#5E1605', mid = '#E8441A', front, dotFill }) {
  let s = '';
  for (let i = layers; i >= 1; i--) {
    const col = mixHex(deep, mid, (layers - i) / (layers - 1));
    s += `<g transform="translate(${(i * dx).toFixed(2)} ${(i * dy).toFixed(2)})"><path d="${ARCH}" fill="none" stroke="${col}" stroke-width="11" stroke-linecap="round" stroke-linejoin="round"/>${i <= Math.ceil(layers / 3) ? `<circle cx="50" cy="63" r="8.5" fill="${col}"/>` : ''}</g>`;
  }
  s += `<path d="${ARCH}" fill="none" stroke="${front}" stroke-width="11" stroke-linecap="round" stroke-linejoin="round"/><circle cx="50" cy="63" r="8.5" fill="${dotFill}"/>`;
  return s;
}

function glassOrb(size = 240, label = 'Adsum glass orb icon') {
  const b = uid('ob'), rim = uid('rm'), sp = uid('sp'), gl = uid('gl'), ds = uid('ds'), bl = uid('bl'), bw = uid('bw'), fl = uid('fl'), cl = uid('cl');
  const inner = `<defs>
    <radialGradient id="${b}" cx=".35" cy=".26" r=".9"><stop offset="0" stop-color="#3F6078"/><stop offset=".32" stop-color="#1B3A50"/><stop offset=".72" stop-color="#0A1B28"/><stop offset="1" stop-color="#040C12"/></radialGradient>
    <linearGradient id="${rim}" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".75"/><stop offset=".45" stop-color="#fff" stop-opacity="0"/><stop offset="1" stop-color="${C.signal}" stop-opacity=".85"/></linearGradient>
    <radialGradient id="${sp}" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="#fff" stop-opacity=".55"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></radialGradient>
    <radialGradient id="${gl}" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="${C.signal}" stop-opacity=".9"/><stop offset=".45" stop-color="${C.signal}" stop-opacity=".35"/><stop offset="1" stop-color="${C.signal}" stop-opacity="0"/></radialGradient>
    <linearGradient id="${bw}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#FFFFFF"/><stop offset="1" stop-color="#C7D3DD"/></linearGradient>
    ${dotSphere(ds)}
    <filter id="${bl}" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="9"/></filter>
    <filter id="${fl}" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="4"/></filter>
    <clipPath id="${cl}"><circle cx="120" cy="112" r="100"/></clipPath>
  </defs>
  <ellipse cx="120" cy="226" rx="72" ry="8" fill="#000" opacity=".5" filter="url(#${fl})"/>
  <circle cx="120" cy="112" r="100" fill="url(#${b})"/>
  <g clip-path="url(#${cl})"><ellipse cx="120" cy="206" rx="80" ry="34" fill="${C.signal}" opacity=".38" filter="url(#${bl})"/></g>
  <circle cx="120" cy="112" r="99" fill="none" stroke="url(#${rim})" stroke-width="2"/>
  <ellipse cx="86" cy="50" rx="54" ry="26" transform="rotate(-28 86 50)" fill="url(#${sp})"/>
  <g transform="translate(120 114) scale(1.22) translate(-50 -49)">
    <path d="${ARCH}" fill="none" stroke="#000" stroke-opacity=".5" stroke-width="11" stroke-linecap="round" stroke-linejoin="round" transform="translate(1.5 3)" filter="url(#${fl})"/>
    <path d="${ARCH}" fill="none" stroke="url(#${bw})" stroke-width="11" stroke-linecap="round" stroke-linejoin="round"/>
    <circle cx="50" cy="63" r="22" fill="url(#${gl})"/>
    <circle cx="50" cy="63" r="8.5" fill="url(#${ds})"/>
  </g>`;
  return svg(size, size, '0 0 240 240', inner, label);
}

function extrudedMark(size = 260, label = 'Adsum extruded 3D mark') {
  const bw = uid('xb'), ds = uid('xd'), fl = uid('xf'), gl = uid('xg');
  const inner = `<defs>
    <linearGradient id="${bw}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#FFFFFF"/><stop offset="1" stop-color="#C9D6E0"/></linearGradient>
    ${dotSphere(ds)}
    <radialGradient id="${gl}" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="${C.signal}" stop-opacity=".5"/><stop offset="1" stop-color="${C.signal}" stop-opacity="0"/></radialGradient>
    <filter id="${fl}" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="6"/></filter>
  </defs>
  <ellipse cx="136" cy="238" rx="86" ry="10" fill="#000" opacity=".45" filter="url(#${fl})"/>
  <g transform="translate(26 -16) scale(2.2)">
    <circle cx="52" cy="66" r="24" fill="url(#${gl})"/>
    ${extruded({ layers: 18, dx: 0.8, dy: 1.0, deep: '#052A33', mid: '#14C4C0', front: `url(#${bw})`, dotFill: `url(#${ds})` })}
  </g>`;
  return svg(size, size, '0 0 260 260', inner, label);
}

function glossTile(size = 240, kind = 'ink', label = 'Adsum 3D app icon') {
  const body = uid('tb'), rim = uid('tr'), gloss = uid('tg'), bw = uid('tw'), ds = uid('td'), sh = uid('ts'), cl = uid('tc'), gl = uid('tl'), wf = uid('tf');
  const K = {
    ink: { top: '#2C5068', bot: C.ink, deep: '#052A33', mid: '#14C4C0', front: ['#FFFFFF', '#C9D6E0'], glow: C.signal, rimA: '#fff' },
    signal: { top: '#46DAD6', bot: '#0B8F8C', deep: '#043A3C', mid: '#0A7774', front: ['#FFFFFF', '#DCE9EF'], glow: '#CFFFFC', rimA: '#fff' },
    bone: { top: '#FFFFFF', bot: '#D5DEE6', deep: '#06424A', mid: '#10B3B0', front: ['#2C5068', '#0F2433'], glow: C.signal, rimA: '#fff' },
  }[kind];
  const inner = `<defs>
    <linearGradient id="${body}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${K.top}"/><stop offset="1" stop-color="${K.bot}"/></linearGradient>
    <linearGradient id="${rim}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${K.rimA}" stop-opacity=".55"/><stop offset=".4" stop-color="${K.rimA}" stop-opacity="0"/><stop offset="1" stop-color="${K.glow}" stop-opacity=".35"/></linearGradient>
    <linearGradient id="${gloss}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".30"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></linearGradient>
    <linearGradient id="${bw}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${K.front[0]}"/><stop offset="1" stop-color="${K.front[1]}"/></linearGradient>
    <radialGradient id="${gl}" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="${K.glow}" stop-opacity=".6"/><stop offset="1" stop-color="${K.glow}" stop-opacity="0"/></radialGradient>
    ${dotSphere(ds)}
    <filter id="${sh}" x="-30%" y="-30%" width="160%" height="170%"><feGaussianBlur stdDeviation="9"/></filter>
    <clipPath id="${cl}"><rect x="20" y="14" width="200" height="200" rx="48"/></clipPath>
  </defs>
  <rect x="26" y="30" width="188" height="196" rx="48" fill="#000" opacity=".42" filter="url(#${sh})"/>
  <rect x="20" y="14" width="200" height="200" rx="48" fill="url(#${body})"/>
  <g clip-path="url(#${cl})"><ellipse cx="120" cy="40" rx="150" ry="62" fill="url(#${gloss})"/></g>
  <rect x="21" y="15" width="198" height="198" rx="47" fill="none" stroke="url(#${rim})" stroke-width="2"/>
  <g transform="translate(120 114) scale(1.45) translate(-50 -49)">
    <circle cx="52" cy="66" r="24" fill="url(#${gl})"/>
    ${extruded({ layers: 8, dx: 0.7, dy: 0.95, deep: K.deep, mid: K.mid, front: `url(#${bw})`, dotFill: kind === 'signal' ? '#F2FFFE' : `url(#${ds})` })}
  </g>`;
  return svg(size, size, '0 0 240 240', inner, label);
}

// ---------- the floating orb and its states (160 x 160)
const brackets = (col, sw = 4) =>
  `<g fill="none" stroke="${col}" stroke-width="${sw}" stroke-linecap="round" stroke-linejoin="round"><path d="M20 42 V28 Q20 20 28 20 H42"/><path d="M118 20 H132 Q140 20 140 28 V42"/><path d="M140 118 V132 Q140 140 132 140 H118"/><path d="M42 140 H28 Q20 140 20 132 V118"/></g>`;
const ripples = (col) =>
  [[48, 0.6], [57, 0.34], [66, 0.17]].map(([r, o]) => `<circle cx="80" cy="80" r="${r}" fill="none" stroke="${col}" stroke-opacity="${o}" stroke-width="2"/>`).join('');
const lensTicks = (col) => {
  let s = '';
  for (let i = 0; i < 24; i++) {
    const a = (i / 24) * Math.PI * 2, r1 = 52, r2 = i % 2 ? 56 : 60;
    s += `<path d="M${(80 + Math.cos(a) * r1).toFixed(1)} ${(80 + Math.sin(a) * r1).toFixed(1)} L${(80 + Math.cos(a) * r2).toFixed(1)} ${(80 + Math.sin(a) * r2).toFixed(1)}"/>`;
  }
  return `<g fill="none" stroke="${col}" stroke-width="2" stroke-linecap="round" stroke-opacity=".75">${s}</g>`;
};
function orbState(state, size = 160, label) {
  const b = uid('ob'), gl = uid('og'), ds = uid('od');
  const dotCol = { idle: '#7C93A8', ears: C.pulse, eyes: C.ember, camera: C.ember, full: C.signal }[state];
  const ring = { idle: 'rgba(245,247,250,.22)', ears: C.pulse, eyes: C.ember, camera: C.bone, full: C.bone }[state];
  let layers = '';
  if (state === 'ears' || state === 'full') layers += ripples(C.pulse);
  if (state === 'eyes' || state === 'full') layers += brackets(C.ember);
  if (state === 'camera') layers += lensTicks(C.bone) + `<circle cx="124" cy="36" r="11" fill="${C.ember}" opacity=".28"/><circle cx="124" cy="36" r="6" fill="${C.ember}"/>`;
  const glow = state === 'idle' ? '' : `<circle cx="80" cy="${80 + 3}" r="22" fill="url(#${gl})"/>`;
  const inner = `<defs>
    <radialGradient id="${b}" cx=".36" cy=".28" r=".95"><stop offset="0" stop-color="#2F5670"/><stop offset=".55" stop-color="#14303F"/><stop offset="1" stop-color="#06121B"/></radialGradient>
    <radialGradient id="${gl}" cx=".5" cy=".5" r=".5"><stop offset="0" stop-color="${dotCol}" stop-opacity=".55"/><stop offset="1" stop-color="${dotCol}" stop-opacity="0"/></radialGradient>
  </defs>
  ${layers}
  <circle cx="80" cy="80" r="38" fill="url(#${b})"/>
  <circle cx="80" cy="80" r="37.2" fill="none" stroke="${ring}" stroke-width="1.6"/>
  ${glow}
  <g transform="translate(80 81) scale(.5) translate(-50 -49)">${markPaths(C.bone, dotCol)}</g>`;
  return svg(size, size, '0 0 160 160', inner, label || `Adsum orb, ${state}`);
}

// ---------- sense icons (24 grid, 1.75 stroke)
const senseIcon = (kind, size = 24, col = 'currentColor') => {
  const p = {
    mic: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>',
    audio: '<path d="M4 9v6h4l5 4V5L8 9H4z"/><path d="M16.5 9a4 4 0 0 1 0 6M19 6.5a8 8 0 0 1 0 11"/>',
    screen: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/>',
    camera: '<path d="M3 8a2 2 0 0 1 2-2h2.5l1.2-1.6h6.6L16.5 6H19a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><circle cx="12" cy="12.5" r="3.5"/>',
    media: '<rect x="3" y="5" width="18" height="14" rx="2"/><circle cx="9" cy="10" r="1.6"/><path d="M3 17l5-5 4 4 3-3 6 6"/>',
  }[kind];
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="${col}" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${p}</svg>`;
};

// ---------- tray / favicon (16 grid)
const trayIcon = (size, fg, dot, dotOpacity = 1, label = 'Adsum tray icon', ring) =>
  svg(size, size, '0 0 16 16', `<path d="M3.2 13.2 L8 2.8 L12.8 13.2" fill="none" stroke="${fg}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><circle cx="8" cy="10.4" r="1.6" fill="${dot}" opacity="${dotOpacity}"/>${ring ? `<circle cx="8" cy="10.4" r="3.1" fill="none" stroke="${ring}" stroke-width="0.9"/>` : ''}`, label);
const favicon = (size) =>
  svg(size, size, '0 0 32 32', `<rect width="32" height="32" rx="8" fill="${C.ink}"/><path d="M8 24 L16 7 L24 24" fill="none" stroke="${C.bone}" stroke-width="3.6" stroke-linecap="round" stroke-linejoin="round"/><circle cx="16" cy="19.6" r="3" fill="${C.signal}"/>`, 'Adsum favicon');

module.exports = { C, F: null, uid, svg, markPaths, markSvg, wordmarkSvg, lockupHSvg, lockupVSvg, flatTile, glassOrb, extrudedMark, glossTile, orbState, senseIcon, trayIcon, favicon, squirclePath, mixHex, wmPaths };
