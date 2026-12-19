// Builds online-call test clips (codec damage) from the clean TTS sample. Real Opus via the `opusscript` npm package (WASM libopus).
// Usage: node make-call-clips.mjs <opusscript-module-dir> [modelsDir] [outDir]
//   e.g. node make-call-clips.mjs C:\...\callbench\node_modules\opusscript
// Clips (16 kHz mono WAV): opus16, opus8_loss5, g711, room_opus16, cheapmic_opus16
// Packet loss uses libopus PLC (decode of an empty packet; the wrapper conceals 180 ms internally, we keep the first 20 ms).
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const OpusScript = createRequire(import.meta.url)(path.resolve(process.argv[2]));
const models = path.resolve(process.argv[3] || path.join(here, '..', '..', '.models'));
const outDir = path.resolve(process.argv[4] || path.join(models, 'call'));
fs.mkdirSync(outDir, { recursive: true });
const SR = 16000, FR = 320; // 20 ms

function readWav(file) {
  const b = fs.readFileSync(file); let i = 12;
  while (i + 8 <= b.length) {
    const id = b.toString('ascii', i, i + 4), len = b.readUInt32LE(i + 4);
    if (id === 'data') { const n = Math.min(len, b.length - i - 8) >> 1; const o = new Float32Array(n); for (let k = 0; k < n; k++) o[k] = b.readInt16LE(i + 8 + 2 * k) / 32768; return o; }
    i += 8 + len + (len & 1);
  }
  throw new Error('no data ' + file);
}
function writeWav(file, x) {
  const b = Buffer.alloc(44 + x.length * 2);
  b.write('RIFF', 0); b.writeUInt32LE(36 + x.length * 2, 4); b.write('WAVEfmt ', 8);
  b.writeUInt32LE(16, 16); b.writeUInt16LE(1, 20); b.writeUInt16LE(1, 22); b.writeUInt32LE(SR, 24); b.writeUInt32LE(SR * 2, 28); b.writeUInt16LE(2, 32); b.writeUInt16LE(16, 34);
  b.write('data', 36); b.writeUInt32LE(x.length * 2, 40);
  for (let k = 0; k < x.length; k++) b.writeInt16LE(Math.max(-32768, Math.min(32767, Math.round(x[k] * 32767))), 44 + 2 * k);
  fs.writeFileSync(file, b);
}
const rms = (x) => Math.sqrt(x.reduce((s, v) => s + v * v, 0) / Math.max(1, x.length));
let seed = 777; const rnd = () => ((seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296);

function opus(x, bitrate, lossPct = 0) {
  const enc = new OpusScript(SR, 1, OpusScript.Application.VOIP);
  enc.setBitrate(bitrate);
  const dec = new OpusScript(SR, 1, OpusScript.Application.VOIP);
  const nFr = Math.ceil(x.length / FR), out = new Float32Array(nFr * FR);
  let lost = 0;
  for (let f = 0; f < nFr; f++) {
    const pcm = Buffer.alloc(FR * 2);
    for (let i = 0; i < FR; i++) pcm.writeInt16LE(Math.round(Math.max(-1, Math.min(1, x[f * FR + i] || 0)) * 32767), 2 * i);
    const pkt = enc.encode(pcm, FR);
    let dpcm;
    if (rnd() * 100 < lossPct) { lost++; dpcm = dec.decode(Buffer.alloc(0)); } else dpcm = dec.decode(pkt);
    for (let i = 0; i < FR; i++) out[f * FR + i] = dpcm.readInt16LE(2 * i) / 32768;
  }
  enc.delete?.(); dec.delete?.();
  if (lossPct) console.log(`  lost ${lost}/${nFr} frames`);
  return out.subarray(0, x.length);
}

// RBJ biquads
function biquad(x, type, fc) {
  const w = 2 * Math.PI * fc / SR, q = 0.7071, al = Math.sin(w) / (2 * q), c = Math.cos(w);
  let b0, b1, b2; const a0 = 1 + al, a1 = -2 * c, a2 = 1 - al;
  if (type === 'lp') { b0 = (1 - c) / 2; b1 = 1 - c; b2 = b0; } else { b0 = (1 + c) / 2; b1 = -(1 + c); b2 = b0; }
  const y = new Float32Array(x.length); let x1 = 0, x2 = 0, y1 = 0, y2 = 0;
  for (let i = 0; i < x.length; i++) {
    const v = (b0 * x[i] + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2) / a0; x2 = x1; x1 = x[i]; y2 = y1; y1 = v; y[i] = v;
  }
  return y;
}
const twice = (x, t, fc) => biquad(biquad(x, t, fc), t, fc);
const bandlimit = (x, lo, hi) => twice(twice(x, 'hp', lo), 'lp', hi);

function mulaw(v) { // v in [-1,1] -> 8-bit code -> back
  const mu = 255, s = Math.sign(v), a = Math.min(1, Math.abs(v));
  const c = Math.round(((s * Math.log(1 + mu * a)) / Math.log(1 + mu)) * 127); // 8-bit signed quantization
  const r = Math.sign(c) * (Math.pow(1 + mu, Math.abs(c) / 127) - 1) / mu; return r;
}
function g711(x) {
  const lp = twice(x, 'lp', 3400), n = Math.floor(lp.length / 2), d = new Float32Array(n);
  for (let i = 0; i < n; i++) d[i] = mulaw(lp[2 * i]);
  const up = new Float32Array(x.length);
  for (let i = 0; i < n; i++) { up[2 * i] = d[i]; up[2 * i + 1] = (d[i] + (d[i + 1] ?? d[i])) / 2; }
  return twice(up, 'lp', 3600);
}

const clean = readWav(path.join(models, 'speech-sample.wav')), N = clean.length;
const far = readWav(path.join(models, 'noise', 'farfield.wav'));
const babble = new Float32Array(N);
[0, 4, 9, 14].forEach((off, v) => {
  const t = readWav(path.join(models, 'noise', `babble-${v + 1}.wav`)), g = 1 / (rms(t) || 1);
  for (let i = 0; i < N; i++) babble[i] += t[(i + off * SR) % t.length] * g * 0.25;
});
const norm = (x) => { let pk = 0; for (const v of x) pk = Math.max(pk, Math.abs(v)); const g = pk > 0.9 ? 0.9 / pk : 1; return Float32Array.from(x, (v) => v * g); };
const save = (name, x) => { writeWav(path.join(outDir, name + '.wav'), norm(x)); console.log('wrote', name); };

save('opus16', opus(clean, 16000));
save('opus8_loss5', opus(clean, 8000, 5));
save('g711', g711(clean));
save('room_opus16', opus(far, 16000));
const k = rms(clean) / (rms(babble) * Math.pow(10, 15 / 20));
const cheap = bandlimit(Float32Array.from(clean, (v, i) => v + k * babble[i]), 300, 3400);
save('cheapmic_opus16', opus(cheap, 16000));
