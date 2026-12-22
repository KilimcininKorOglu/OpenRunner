/** Shows the log of one step and follows it while the step runs. */

import { get, repeat } from "./api.js";
import { el, icon } from "./dom.js";
import { LineReader } from "./log_lines.js";
import { clock, t } from "./texts.js";

const WAIT = 1500;

/** The lines that are shown before the reader asks for more. */
const LINES_AT_ONCE = 20000;

/** The lines of one block, which the browser lays out only when seen. */
const BLOCK_LINES = 200;

/** The style of a color: 0 to 15 are classes, which the theme colors. */
function paint(element, name, color) {
  if (typeof color === "number") {
    element.classList.add(`${name}-${color}`);
  } else if (color) {
    element.style[name === "fg" ? "color" : "backgroundColor"] = color;
  }
}

function pieceNode({ text, style }) {
  const marks = ["bold", "faint", "italic", "underline"].filter((mark) => style[mark]);
  if ((style.bg ?? null) !== null) {
    marks.push("painted");
  }
  if (marks.length === 0 && (style.fg ?? null) === null) {
    return text;
  }
  const span = el("span", { class: marks.join(" ") }, text);
  paint(span, "fg", style.fg);
  paint(span, "bg", style.bg);
  return span;
}

function lineNode(line) {
  return el(
    "div",
    { class: `line line-${line.kind}` },
    el("span", { class: "number" }, String(line.number)),
    line.time && el("time", { datetime: line.time }, clock(line.time)),
    el("span", { class: "text" }, ...line.pieces.map(pieceNode)),
  );
}

/** The lines of a log, with a part to open for each group. */
class Lines {
  #root;
  #reader = new LineReader();
  /** Where new lines go: the log or its open group. */
  #parent;
  #block = null;

  constructor(root) {
    this.#root = root;
    this.#parent = root;
  }

  /** Adds the lines that `text` completes and returns their count. */
  add(text) {
    const lines = this.#reader.push(text);
    for (const line of lines) {
      this.#place(line);
    }
    return lines.length;
  }

  #place(line) {
    if (line.kind === "group") {
      this.#leave();
      this.#parent = el("div", { class: "group-lines" });
      const title = el("summary", {}, icon("chevron"), lineNode(line));
      this.#root.append(el("details", { class: "group" }, title, this.#parent));
    } else if (line.kind === "endgroup") {
      this.#leave();
    } else {
      this.#append(lineNode(line));
    }
  }

  #leave() {
    this.#parent = this.#root;
    this.#block = null;
  }

  #append(node) {
    if (this.#block === null || this.#block.childElementCount >= BLOCK_LINES) {
      this.#block = el("div", { class: "lines" });
      this.#parent.append(this.#block);
    }
    this.#block.append(node);
  }
}

function isAtEnd() {
  const page = document.documentElement;
  return page.scrollHeight - page.scrollTop - page.clientHeight < 80;
}

/**
 * Shows the log at `path` in `container` until `signal` ends it. `ended`
 * tells whether the step writes no more, and `follows` whether the page
 * should stay at the end of the log.
 */
export function showLog(container, path, signal, { ended, follows }) {
  const root = el("div", { class: "log-lines" });
  const lines = new Lines(root);
  const notice = el("p", { class: "log-notice" }, t("log.waiting"));
  container.append(root, notice);
  let next = { block: 1, offset: 0 };
  let shown = 0;
  let allowed = LINES_AT_ONCE;

  const askForMore = () => {
    const more = el("button", { type: "button", class: "button" }, t("log.more"));
    more.addEventListener("click", () => {
      allowed = shown + LINES_AT_ONCE;
      more.remove();
      read();
    });
    container.append(more);
  };

  /** Adds the next part; returns whether more is there already. */
  const readPart = async () => {
    const atEnd = follows() && isAtEnd();
    const part = await get(`${path}?block=${next.block}&offset=${next.offset}`, signal);
    shown += lines.add(part.text);
    next = part.next;
    if (atEnd) {
      window.scrollTo(0, document.documentElement.scrollHeight);
    }
    return part.more;
  };

  /** Reads what is there; returns whether to look again later. */
  const readOn = async () => {
    // Asked before the read, so that the last lines are not missed.
    const last = ended();
    let more = await readPart();
    while (more && shown < allowed) {
      more = await readPart();
    }
    notice.textContent = t(last ? "log.empty" : "log.waiting");
    notice.hidden = more || (last && shown > 0);
    if (more) {
      askForMore();
    }
    return !more && !last;
  };
  const read = () => repeat(signal, WAIT, readOn);
  read();
}
