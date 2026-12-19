// Builds noisy test clips from the clean TTS sample: babble (3-4 overlapping TTS voices) + light pink noise
// at SNR 10 and 5 dB, plus a "far-field" variant (10 dB mix + synthetic room reverb).
// Usage: node make-noisy.mjs  (run scripts/make-babble.ps1 first with Windows PowerShell 5.1)
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const models = path.resolve(here, '..', '..', '.models');
const noiseDir = path.join(models, 'noise');
const SR = 16000;

function readWav(file) {
  const b = fs.readFileSync(file);
  let i = 12;
  while (i + 8 <= b.length) {
    const id = b.toString('ascii', i, i + 4);
    const len = b.readUInt32LE(i + 4);
    if (id === 'data') {
      const n = Math.min(len, b.length - i - 8) >> 1;
      const out = new Float32Array(n);
      for (let k = 0; k < n; k++) out[k] = b.readInt16LE(i + 8 + 2 * k) / 32768;
      return out;
    }
    i += 8 + len + (len & 1);
  }
  throw new Error('no data chunk in ' + file);
}

function writeWav(file, x) {
  const b = Buffer.alloc(44 + x.length * 2);
  b.write('RIFF', 0); b.writeUInt32LE(36 + x.length * 2, 4); b.write('WAVEfmt ', 8);
  b.writeUInt32LE(16, 16); b.writeUInt16LE(1, 20); b.writeUInt16LE(1, 22);
  b.writeUInt32LE(SR, 24); b.writeUInt32LE(SR * 2, 28); b.writeUInt16LE(2, 32); b.writeUInt16LE(16, 34);
  b.write('data', 36); b.writeUInt32LE(x.length * 2, 40);
  for (let k = 0; k < x.length; k++) b.writeInt16LE(Math.max(-32768, Math.min(32767, Math.round(x[k] * 32767))), 44 + 2 * k);
  fs.writeFileSync(file, b);
}

const rms = (x) => Math.sqrt(x.reduce((s, v) => s + v * v, 0) / Math.max(1, x.length));

// deterministic PRNG so clips are reproducible
let seed = 12345;
const rnd = () => ((seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296);
const gauss = () => Math.sqrt(-2 * Math.log(rnd() + 1e-12)) * Math.cos(2 * Math.PI * rnd());

// Paul Kellet's pink-noise filter
function pink(n) {
  const out = new Float32Array(n);
  let b0 = 0, b1 = 0, b2 = 0, b3 = 0, b4 = 0, b5 = 0, b6 = 0;
  for (let i = 0; i < n; i++) {
    const w = gauss();
    b0 = 0.99886 * b0 + w * 0.0555179; b1 = 0.99332 * b1 + w * 0.0750759; b2 = 0.969 * b2 + w * 0.153852;
    b3 = 0.8665 * b3 + w * 0.3104856; b4 = 0.55 * b4 + w * 0.5329522; b5 = -0.7616 * b5 - w * 0.016898;
    out[i] = b0 + b1 + b2 + b3 + b4 + b5 + b6 + w * 0.5362; b6 = w * 0.115926;
  }
  return out;
}

// keyboard-ish clicks: short decaying noise bursts at random times
function clicks(n) {
  const out = new Float32Array(n);
  let t = Math.floor(rnd() * 4000);
  while (t < n) {
    const amp = 0.3 + 0.7 * rnd();
    for (let k = 0; k < 300 && t + k < n; k++) out[t + k] += amp * gauss() * Math.exp(-k / 40);
    t += Math.floor(1500 + rnd() * 9000);
  }
  return out;
}

function reverb(x) {
  // 4 parallel feedback combs + 2 series allpass (Schroeder), ~0.6 s tail; wet-heavy to mimic a distant source
  const n = x.length + SR; // tail
  const combs = [[0.0297, 0.78], [0.0371, 0.76], [0.0411, 0.74], [0.0437, 0.72]];
  const wet = new Float32Array(n);
  for (const [d, g] of combs) {
    const D = Math.round(d * SR);
    const buf = new Float32Array(n);
    for (let i = 0; i < n; i++) {
      const xin = i < x.length ? x[i] : 0;
      buf[i] = xin + (i >= D ? g * buf[i - D] : 0);
      wet[i] += buf[i] * 0.25;
    }
  }
  for (const [d, g] of [[0.005, 0.7], [0.0017, 0.7]]) {
    const D = Math.round(d * SR);
    const y = new Float32Array(n);
    for (let i = 0; i < n; i++) {
      const xi = wet[i], xd = i >= D ? wet[i - D] : 0, yd = i >= D ? y[i - D] : 0;
      y[i] = -g * xi + xd + g * yd;
    }
    wet.set(y);
  }
  const out = new Float32Array(n);
  for (let i = 0; i < n; i++) out[i] = 0.35 * (i < x.length ? x[i] : 0) + 0.65 * wet[i] * 0.35;
  // simple one-pole low-pass (~4 kHz) for room absorption
  const a = Math.exp(-2 * Math.PI * 4000 / SR);
  let z = 0;
  for (let i = 0; i < n; i++) { z = (1 - a) * out[i] + a * z; out[i] = z; }
  return out.subarray(0, x.length);
}

const clean = readWav(path.join(models, 'speech-sample.wav'));
const N = clean.length;

// babble: 4 voices, started at different offsets so the speech overlaps
const offsets = [0, 4, 9, 14].map((s) => s * SR);
const babble = new Float32Array(N);
for (let v = 0; v < 4; v++) {
  const t = readWav(path.join(noiseDir, `babble-${v + 1}.wav`));
  const g = 1 / (rms(t) || 1);
  for (let i = 0; i < N; i++) babble[i] += t[(i + offsets[v]) % t.length] * g * 0.25;
}
// light HVAC (pink) and keyboard clicks, about -14 dB re babble
const p = pink(N), c = clicks(N);
const bg = new Float32Array(N);
const pr = rms(p), cr = rms(c), br = rms(babble);
for (let i = 0; i < N; i++) bg[i] = babble[i] + (p[i] / pr) * br * 0.15 + (c[i] / (cr || 1)) * br * 0.1;

function mix(snrDb) {
  const k = rms(clean) / (rms(bg) * Math.pow(10, snrDb / 20));
  const y = new Float32Array(N);
  for (let i = 0; i < N; i++) y[i] = clean[i] + k * bg[i];
  return y;
}
const norm = (x) => {
  let pk = 0; for (const v of x) pk = Math.max(pk, Math.abs(v));
  const g = pk > 0.9 ? 0.9 / pk : 1; return Float32Array.from(x, (v) => v * g);
};

writeWav(path.join(noiseDir, 'babble10.wav'), norm(mix(10)));
writeWav(path.join(noiseDir, 'babble5.wav'), norm(mix(5)));
const far = reverb(mix(10));
const target = rms(clean), farR = rms(far);
writeWav(path.join(noiseDir, 'farfield.wav'), norm(Float32Array.from(far, (v) => (v * target) / farR)));
console.log('wrote babble10.wav babble5.wav farfield.wav to', noiseDir, `(${(N / SR).toFixed(1)} s)`);
