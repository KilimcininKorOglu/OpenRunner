/** Reads the text of a step log into lines with their kind and colors. */

/** The time in front of a line; a line inside a message has none. */
const TIME = /^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)\.\d{7}Z /;

const MARKER = /^##\[(group|endgroup|error|warning|notice|debug|command|section)\]/;

/** An escape sequence: one with parameters, an operating system command, or
 * a short one. */
const ESCAPE = /\x1b\[([0-?]*)[ -/]*([@-~])|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\^_]/g;

/** What each simple style code changes. */
const CODES = new Map([
  [0, () => ({})],
  [1, (style) => ({ ...style, bold: true })],
  [2, (style) => ({ ...style, faint: true })],
  [3, (style) => ({ ...style, italic: true })],
  [4, (style) => ({ ...style, underline: true })],
  [22, (style) => ({ ...style, bold: false, faint: false })],
  [23, (style) => ({ ...style, italic: false })],
  [24, (style) => ({ ...style, underline: false })],
  [39, (style) => ({ ...style, fg: null })],
  [49, (style) => ({ ...style, bg: null })],
]);
for (let color = 0; color < 8; color += 1) {
  CODES.set(30 + color, (style) => ({ ...style, fg: color }));
  CODES.set(40 + color, (style) => ({ ...style, bg: color }));
  CODES.set(90 + color, (style) => ({ ...style, fg: color + 8 }));
  CODES.set(100 + color, (style) => ({ ...style, bg: color + 8 }));
}

function isByte(value) {
  return Number.isInteger(value) && value >= 0 && value <= 255;
}

/** One of the 256 colors: 0 to 15 are the ones of the theme. */
function indexed(index) {
  if (!isByte(index)) {
    return null;
  }
  if (index < 16) {
    return index;
  }
  if (index >= 232) {
    const gray = 8 + (index - 232) * 10;
    return `rgb(${gray}, ${gray}, ${gray})`;
  }
  const level = (step) => (step === 0 ? 0 : 55 + step * 40);
  const cube = index - 16;
  const parts = [Math.floor(cube / 36), Math.floor(cube / 6) % 6, cube % 6];
  return `rgb(${parts.map(level).join(", ")})`;
}

/** The color after a code 38 or 48 and the number of codes it takes. */
function extended([mode, ...codes]) {
  if (mode === 5) {
    return { color: indexed(codes[0]), length: 2 };
  }
  const parts = codes.slice(0, 3);
  if (mode === 2 && parts.length === 3 && parts.every(isByte)) {
    return { color: `rgb(${parts.join(", ")})`, length: 4 };
  }
  return { color: null, length: codes.length + 1 };
}

/** `style` after the codes of one style sequence. */
function restyled(style, parameters) {
  const codes = parameters.split(/[;:]/).map(Number);
  let next = style;
  for (let at = 0; at < codes.length; at += 1) {
    if (codes[at] === 38 || codes[at] === 48) {
      const { color, length } = extended(codes.slice(at + 1));
      next = { ...next, [codes[at] === 38 ? "fg" : "bg"]: color };
      at += length;
    } else {
      next = CODES.get(codes[at])?.(next) ?? next;
    }
  }
  return next;
}

/** `text` as pieces that each have one style. Other escape sequences go. */
export function styled(text) {
  const pieces = [];
  let style = {};
  let from = 0;
  const add = (to) => {
    if (to > from) {
      pieces.push({ text: text.slice(from, to), style });
    }
  };
  for (const found of text.matchAll(ESCAPE)) {
    add(found.index);
    from = found.index + found[0].length;
    if (found[2] === "m") {
      style = restyled(style, found[1]);
    }
  }
  add(text.length);
  return pieces;
}

/** Reads the parts of one log in their order. */
export class LineReader {
  #rest = "";
  #number = 0;

  /** The lines that `text` completes. */
  push(text) {
    const lines = (this.#rest + text).split("\n");
    this.#rest = lines.pop();
    return lines.map((line) => this.#read(line));
  }

  #read(line) {
    this.#number += 1;
    const time = TIME.exec(line);
    const message = line.slice(time?.[0].length ?? 0).replace(/\r$/, "");
    const marker = MARKER.exec(message);
    return {
      number: this.#number,
      time: time ? `${time[1]}Z` : null,
      kind: marker?.[1] ?? "text",
      pieces: styled(message.slice(marker?.[0].length ?? 0)),
    };
  }
}
