// Word error rate. Usage: node wer.mjs "<hypothesis>" [reference-file-or-text]   -> prints WER as a percentage
// Also importable: import { wer, normalize } from './wer.mjs'
// Normalisation: lowercase, strip punctuation, "N%" -> "N percent", small numbers spelled out ("4" == "four").
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ONES = ['zero', 'one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight', 'nine', 'ten', 'eleven', 'twelve',
  'thirteen', 'fourteen', 'fifteen', 'sixteen', 'seventeen', 'eighteen', 'nineteen'];
const TENS = ['', '', 'twenty', 'thirty', 'forty', 'fifty', 'sixty', 'seventy', 'eighty', 'ninety'];
function spell(n) {
  if (n < 20) return ONES[n];
  if (n < 100) return TENS[Math.floor(n / 10)] + (n % 10 ? ' ' + ONES[n % 10] : '');
  if (n < 1000) return ONES[Math.floor(n / 100)] + ' hundred' + (n % 100 ? ' ' + spell(n % 100) : '');
  return String(n);
}

export function normalize(s) {
  return s
    .toLowerCase()
    .replace(/(\d+)\s*%/g, '$1 percent')
    .replace(/\d+/g, (m) => spell(parseInt(m, 10)))
    .replace(/[^a-z\s']/g, ' ')
    .replace(/'/g, '')
    .replace(/\bper cent\b/g, 'percent')
    .replace(/\bone on one\b/g, 'one on one')
    .split(/\s+/)
    .filter(Boolean);
}

export function wer(hyp, ref) {
  const h = normalize(hyp), r = normalize(ref);
  const d = Array.from({ length: r.length + 1 }, (_, i) => [i, ...Array(h.length).fill(0)]);
  for (let j = 0; j <= h.length; j++) d[0][j] = j;
  for (let i = 1; i <= r.length; i++)
    for (let j = 1; j <= h.length; j++)
      d[i][j] = Math.min(d[i - 1][j] + 1, d[i][j - 1] + 1, d[i - 1][j - 1] + (r[i - 1] === h[j - 1] ? 0 : 1));
  return { wer: r.length ? d[r.length][h.length] / r.length : 0, errors: d[r.length][h.length], refWords: r.length };
}

/** The reference sentence text from make-speech-wav.ps1 (the string literals inside $s.Speak(...)). */
export function defaultReference() {
  const f = path.join(path.dirname(fileURLToPath(import.meta.url)), 'make-speech-wav.ps1');
  const src = fs.readFileSync(f, 'utf8');
  const body = src.slice(src.indexOf('.Speak('));
  return [...body.matchAll(/'((?:[^']|'')*)'/g)].map((m) => m[1].replace(/''/g, "'")).join('');
}

if (process.argv[1] && fileURLToPath(import.meta.url) === path.resolve(process.argv[1])) {
  const hyp = process.argv[2] === '-' ? fs.readFileSync(0, 'utf8') : (process.argv[2] ?? '');
  const refArg = process.argv[3];
  const ref = refArg ? (fs.existsSync(refArg) ? fs.readFileSync(refArg, 'utf8') : refArg) : defaultReference();
  const r = wer(hyp, ref);
  console.log(`${(r.wer * 100).toFixed(1)}`);
  console.error(`errors ${r.errors} / ${r.refWords} words`);
}
