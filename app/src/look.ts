// Appearance settings applied as CSS variables (no reload): fonts by role, reading-text scale, UI accent.
// Fallback chains are kept, so a font that is not installed never breaks text. Brand art is never recoloured.
type Look = { font_ui?: string; font_answer?: string; font_code?: string; font_caption?: string; text_scale?: number; accent?: string };

const UI_CHAIN = '"Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif';
const CODE_CHAIN = '"Cascadia Code", "Cascadia Mono", Consolas, monospace';

const fam = (v: string | undefined, chain: string) => {
  const name = (v || "").replace(/["\\;{}<>]/g, "").trim();
  return name ? `"${name}", ${chain}` : chain;
};

function lum(hex: string) {
  const c = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
}
/** Text on the accent: brand ink or white, whichever contrasts more (WCAG). */
export function onAccent(hex: string): string {
  const ink = getComputedStyle(document.documentElement).getPropertyValue("--ink").trim() || "#0a1e2c";
  const la = lum(hex);
  const cInk = (Math.max(la, lum(ink)) + 0.05) / (Math.min(la, lum(ink)) + 0.05);
  const cWhite = (1.05) / (la + 0.05);
  return cInk >= cWhite ? "var(--ink)" : "var(--white)";
}

export function applyLook(s: Look) {
  const r = document.documentElement.style;
  r.setProperty("--font", fam(s.font_ui, UI_CHAIN));
  r.setProperty("--font-a", fam(s.font_answer, "var(--font)"));
  r.setProperty("--mono", fam(s.font_code, CODE_CHAIN));
  r.setProperty("--font-c", fam(s.font_caption, "var(--font)"));
  r.setProperty("--ts", String(Math.min(130, Math.max(90, s.text_scale || 100)) / 100));
  if (s.accent && /^#[0-9a-fA-F]{6}$/.test(s.accent)) {
    r.setProperty("--accent", s.accent);
    r.setProperty("--on-accent", onAccent(s.accent));
  } else {
    r.removeProperty("--accent");
    r.removeProperty("--on-accent");
  }
}
