// Small, safe markdown for answers. Everything is HTML-escaped first; only a fixed set of tags is produced.
// Streaming: text is split into blocks (blank-line separated; code fences kept whole). Finished blocks are rendered
// once and appended; only the last, still-growing block is re-rendered per frame. No full re-parse, no thrash.
import { I } from "./icons";

export function esc(s: string) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function inline(s: string) {
  // code spans first, protected from the other rules
  const codes: string[] = [];
  let t = esc(s).replace(/`([^`\n]+)`/g, (_, c) => {
    codes.push(`<code>${c}</code>`);
    return `\u0000${codes.length - 1}\u0000`;
  });
  t = t
    .replace(/\*\*([^*\n]+)\*\*/g, "<b>$1</b>")
    .replace(/__([^_\n]+)__/g, "<b>$1</b>")
    .replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s).,;:!?]|$)/g, "$1<i>$2</i>")
    .replace(/(^|[\s(])_([^_\n]+)_(?=[\s).,;:!?]|$)/g, "$1<i>$2</i>")
    .replace(/\[([^\]\n]+)\]\((https?:[^)\s]+)\)/g, '<span class="lnk" title="$2">$1</span>');
  return t.replace(/\u0000(\d+)\u0000/g, (_, i) => codes[Number(i)]);
}

/** Split into blocks; an unterminated fence makes the rest one (open) block. */
export function splitBlocks(text: string): string[] {
  const out: string[] = [];
  const lines = text.split("\n");
  let cur: string[] = [];
  let fence = false;
  const flush = () => {
    if (cur.length && cur.some((l) => l.trim())) out.push(cur.join("\n"));
    cur = [];
  };
  for (const l of lines) {
    if (/^\s*```/.test(l)) {
      if (!fence) {
        flush();
        fence = true;
        cur.push(l);
      } else {
        cur.push(l);
        fence = false;
        flush();
      }
      continue;
    }
    if (fence) {
      cur.push(l);
      continue;
    }
    if (!l.trim()) flush();
    else cur.push(l);
  }
  if (cur.length) out.push(cur.join("\n"));
  return out;
}

function table(lines: string[]): string | null {
  if (lines.length < 2 || !/^\s*\|?[\s:-]+\|[\s|:-]*$/.test(lines[1])) return null;
  const cells = (l: string) => l.trim().replace(/^\||\|$/g, "").split("|").map((c) => inline(c.trim()));
  const head = cells(lines[0]);
  const rows = lines.slice(2).map(cells);
  return `<div class="tbl"><table><thead><tr>${head.map((h) => `<th>${h}</th>`).join("")}</tr></thead><tbody>${rows.map((r) => `<tr>${r.map((c) => `<td>${c}</td>`).join("")}</tr>`).join("")}</tbody></table></div>`;
}

/** One block to HTML. */
export function block(b: string): string {
  const fm = /^\s*```([^\n]*)\n?([\s\S]*?)(\n\s*```\s*)?$/.exec(b);
  if (fm && /^\s*```/.test(b)) {
    const lang = esc(fm[1].trim());
    return `<div class="code"><div class="code-h"><span>${lang || "code"}</span><button class="cp" data-copy title="Copy code">${I.copy}</button></div><pre><code>${esc(fm[2])}</code></pre></div>`;
  }
  const lines = b.split("\n");
  if (lines.every((l) => /^\s*\|/.test(l))) {
    const t = table(lines);
    if (t) return t;
  }
  const h = /^(#{1,6})\s+(.*)$/.exec(lines[0]);
  if (h && lines.length === 1) return `<h4>${inline(h[2])}</h4>`;
  if (lines.every((l) => /^\s*>/.test(l))) return `<blockquote>${lines.map((l) => inline(l.replace(/^\s*>\s?/, ""))).join("<br>")}</blockquote>`;
  // lists (possibly preceded by a heading / text line)
  const out: string[] = [];
  let list: "ul" | "ol" | null = null;
  let para: string[] = [];
  const flushP = () => {
    if (para.length) out.push(`<p>${para.map(inline).join("<br>")}</p>`);
    para = [];
  };
  const closeL = () => {
    if (list) out.push(`</${list}>`);
    list = null;
  };
  for (const raw of lines) {
    const line = raw.trimEnd();
    const ul = /^\s*[-*\u2022]\s+(.*)$/.exec(line);
    const ol = /^\s*(\d+)[.)]\s+(.*)$/.exec(line);
    const hh = /^(#{1,6})\s+(.*)$/.exec(line);
    if (ul || ol) {
      flushP();
      const kind = ul ? "ul" : "ol";
      if (list !== kind) {
        closeL();
        out.push(kind === "ol" && ol && ol[1] !== "1" ? `<ol start="${Number(ol[1])}">` : `<${kind}>`);
        list = kind;
      }
      out.push(`<li>${inline(ul ? ul[1] : ol![2])}</li>`);
    } else if (hh) {
      flushP();
      closeL();
      out.push(`<h4>${inline(hh[2])}</h4>`);
    } else {
      closeL();
      para.push(line);
    }
  }
  flushP();
  closeL();
  return out.join("");
}

export function md(text: string) {
  return splitBlocks(text).map(block).join("");
}

/** Incremental renderer for one streaming answer. */
export class Stream {
  private done = 0;
  private tail: HTMLElement;
  constructor(private el: HTMLElement) {
    this.tail = document.createElement("div");
    this.tail.className = "tail";
    el.append(this.tail);
  }
  /** Render `text` (the whole answer so far). */
  update(text: string, final = false) {
    const blocks = splitBlocks(text);
    const stable = final ? blocks.length : Math.max(0, blocks.length - 1);
    while (this.done < stable) {
      const d = document.createElement("div");
      d.className = "blk in";
      d.innerHTML = block(blocks[this.done]);
      this.el.insertBefore(d, this.tail);
      this.done++;
    }
    if (final) {
      this.tail.remove();
    } else {
      this.tail.innerHTML = (blocks.length > stable ? block(blocks[blocks.length - 1]) : "") || "";
    }
  }
}
