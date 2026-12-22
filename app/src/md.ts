// Small, safe markdown for answers. Everything is HTML-escaped first; only a fixed set of tags is produced.
// Streaming: text is split into blocks (blank-line separated; code fences kept whole). Finished blocks are rendered
// once and appended; only the last, still-growing block is re-rendered per frame. No full re-parse, no thrash.
import { I } from "./icons";

export function esc(s: string) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function inline(s: string) {
  // code spans and links first, protected from the other rules
  const held: string[] = [];
  const hold = (html: string) => `\u0000${held.push(html) - 1}\u0000`;
  // `url` is already escaped; a click is handled by the page (open_url), never followed by the webview
  const link = (url: string, label: string) => hold(`<a class="lnk" href="${url}" title="${url}">${label}</a>`);
  let t = esc(s)
    .replace(/`([^`\n]+)`/g, (_, c) => hold(`<code>${c}</code>`))
    .replace(/\[([^\]\n]+)\]\((https?:\/\/(?:[^()\s\u0000]|\([^()\s]*\))+)\)/g, (_, label, url) => link(url, label))
    .replace(/https?:\/\/[^\s\u0000]+/g, (m) => {
      // stop before an escaped < > " and leave sentence punctuation outside the link
      let url = m.split(/&lt;|&gt;|&quot;/)[0].replace(/[.,;:!?*_\]]+$/, "");
      while (url.endsWith(")") && url.split("(").length < url.split(")").length) url = url.slice(0, -1);
      return link(url, url) + m.slice(url.length);
    });
  t = t
    .replace(/\*\*([^*\n]+)\*\*/g, "<b>$1</b>")
    .replace(/__([^_\n]+)__/g, "<b>$1</b>")
    .replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s).,;:!?]|$)/g, "$1<i>$2</i>")
    .replace(/(^|[\s(])_([^_\n]+)_(?=[\s).,;:!?]|$)/g, "$1<i>$2</i>");
  const restore = (x: string): string => x.replace(/\u0000(\d+)\u0000/g, (_, i) => restore(held[Number(i)]));
  return restore(t);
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
  const open: { kind: "ul" | "ol"; indent: number }[] = []; // nested lists; each has one <li> still open
  let para: string[] = [];
  const flushP = () => {
    if (para.length) out.push(`<p>${para.map(inline).join("<br>")}</p>`);
    para = [];
  };
  const closeOne = () => out.push(`</li></${open.pop()!.kind}>`);
  const closeL = () => {
    while (open.length) closeOne();
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trimEnd();
    const ul = /^(\s*)[-*\u2022]\s+(.*)$/.exec(line);
    const ol = /^(\s*)(\d+)[.)]\s+(.*)$/.exec(line);
    const hh = /^(#{1,6})\s+(.*)$/.exec(line);
    // a table can start right under an intro line
    if (line.includes("|") && i + 1 < lines.length) {
      let end = i + 2;
      while (end < lines.length && lines[end].includes("|")) end++;
      const t = table(lines.slice(i, end));
      if (t) {
        flushP();
        closeL();
        out.push(t);
        i = end - 1;
        continue;
      }
    }
    if (ul || ol) {
      flushP();
      const kind = ul ? "ul" : "ol";
      const indent = (ul ?? ol)![1].length;
      while (open.length > 1 && indent < open[open.length - 1].indent) closeOne();
      const top = open[open.length - 1];
      const sibling = !!top && indent < top.indent + 2;
      if (sibling && top.kind === kind) out.push("</li>");
      else {
        if (sibling) closeOne(); // same level, other list type
        out.push(ol && ol[2] !== "1" ? `<ol start="${Number(ol[2])}">` : `<${kind}>`);
        open.push({ kind, indent });
      }
      out.push(`<li>${inline(ul ? ul[2] : ol![3])}`);
    } else if (hh) {
      flushP();
      closeL();
      out.push(`<h4>${inline(hh[2])}</h4>`);
    } else if (open.length && /^\s{2,}\S/.test(line)) {
      out.push(`<br>${inline(line.trim())}`); // wrapped text of the item above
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
