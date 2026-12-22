/**
 * Reads basic Markdown into a tree of `[tag, attributes, ...children]` and
 * texts. A job writes the text, so HTML in it stays text, no image is loaded,
 * and a link leads only to an http or https address.
 */

/** Deeper lists and quotes are read as text. */
const MAX_DEPTH = 8;

/** A longer line is text without any marks. */
const MAX_LINE = 10000;

const FENCE = /^ {0,3}(`{3,}|~{3,})/;
const HEADING = /^ {0,3}(#{1,6})\s(.*)$/;
const RULE = /^ {0,3}([-*_])(?:\s*\1){2,}\s*$/;
const QUOTE = /^ {0,3}> ?/;
const ITEM = /^( *)([-*+]|\d{1,9}[.)])(\s+)(\S.*)$/;
const DIVIDER = /^\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?$/;
const TASK = /^\[([ xX])\]\s+/;

const ADDRESS = String.raw`https?:\/\/[^()\s]{1,2000}`;

/**
 * The marks inside of a line. A mark that is never closed must not be looked
 * for again from each character after it: only a whole run of backticks opens
 * code, and the text in `__` ends at the next `__`.
 */
const INLINE = new RegExp(
  [
    String.raw`\\(?<escaped>[!-/:-@[-\x60{-~])`,
    "(?<!`)(?<ticks>`{1,3})(?!`)(?<code>.{1,2000}?)(?<!`)\\k<ticks>(?!`)",
    String.raw`\[!\[(?<badge>[^\]]{0,300})\]\([^()\s]{1,2000}\)\]\((?<badgeUrl>${ADDRESS})\)`,
    String.raw`!\[(?<image>[^\]]{0,300})\]\([^()\s]{1,2000}\)`,
    String.raw`\[(?<label>[^\]]{1,300})\]\((?<url>${ADDRESS})\)`,
    String.raw`\*\*(?<strong>.{1,2000}?)\*\*`,
    String.raw`\b__(?<strong2>(?:(?!__).){1,2000})__\b`,
    String.raw`~~(?<struck>.{1,2000}?)~~`,
    String.raw`\*(?<emphasis>[^*\s][^*]{0,2000})\*`,
    String.raw`\b_(?<emphasis2>[^_\s][^_]{0,2000})_\b`,
    String.raw`(?<bare>https?:\/\/[^\s<>"'()\[\]]{1,2000})`,
  ].join("|"),
  "g",
);

function link(url, children) {
  // A link inside of another one is only its text.
  const flat = children.flatMap((child) => (child[0] === "a" ? child.slice(2) : [child]));
  return ["a", { href: url, target: "_blank", rel: "noopener noreferrer" }, ...flat];
}

/** The node of each named mark. */
const MARKS = {
  escaped: ({ escaped }) => escaped,
  code: ({ code }) => ["code", {}, code.trim()],
  badge: ({ badge, badgeUrl }) => link(badgeUrl, [badge || badgeUrl]),
  image: ({ image }) => image,
  label: ({ label, url }) => link(url, inline(label)),
  strong: ({ strong }) => ["strong", {}, ...inline(strong)],
  strong2: ({ strong2 }) => ["strong", {}, ...inline(strong2)],
  struck: ({ struck }) => ["del", {}, ...inline(struck)],
  emphasis: ({ emphasis }) => ["em", {}, ...inline(emphasis)],
  emphasis2: ({ emphasis2 }) => ["em", {}, ...inline(emphasis2)],
  bare: ({ bare }) => link(bare, [bare]),
};

function inline(text) {
  if (text.length > MAX_LINE) {
    return [text];
  }
  const nodes = [];
  let from = 0;
  for (const found of text.matchAll(INLINE)) {
    const name = Object.keys(MARKS).find((mark) => found.groups[mark] !== undefined);
    nodes.push(text.slice(from, found.index), MARKS[name](found.groups));
    from = found.index + found[0].length;
  }
  nodes.push(text.slice(from));
  return nodes.filter((node) => node !== "");
}

function fence(lines, at) {
  const open = FENCE.exec(lines[at])?.[1];
  if (!open) {
    return null;
  }
  const closes = (line) => {
    const mark = line.trim();
    return mark.length >= open.length && mark === open[0].repeat(mark.length);
  };
  let end = at + 1;
  while (end < lines.length && !closes(lines[end])) {
    end += 1;
  }
  const code = lines.slice(at + 1, end).join("\n");
  return { node: ["pre", {}, ["code", {}, code]], next: end + 1 };
}

/** `text` without the marks that may close a heading. */
function unclosed(text) {
  let end = text.length;
  while (text[end - 1] === "#") {
    end -= 1;
  }
  return end === 0 || text[end - 1] === " " ? text.slice(0, end).trim() : text;
}

function heading(lines, at) {
  const found = HEADING.exec(lines[at]);
  if (!found) {
    return null;
  }
  const text = unclosed(found[2].trim());
  return { node: [`h${found[1].length}`, {}, ...inline(text)], next: at + 1 };
}

function rule(lines, at) {
  return RULE.test(lines[at]) ? { node: ["hr", {}], next: at + 1 } : null;
}

function quote(lines, at, depth) {
  let end = at;
  while (end < lines.length && QUOTE.test(lines[end])) {
    end += 1;
  }
  if (end === at) {
    return null;
  }
  const inner = lines.slice(at, end).map((line) => line.replace(QUOTE, ""));
  return { node: ["blockquote", {}, ...blocks(inner, depth + 1)], next: end };
}

/** The cells of a table row; `\|` is no border. */
function cells(line) {
  const row = line.trim().replace(/^\|/, "").replace(/(^|[^\\])\|$/, "$1");
  return row.split(/(?<!\\)\|/).map((cell) => cell.trim().replaceAll("\\|", "|"));
}

function alignment(cell) {
  if (!cell.endsWith(":")) {
    return {};
  }
  return { class: cell.startsWith(":") ? "center" : "right" };
}

function table(lines, at) {
  if (!lines[at].includes("|") || !DIVIDER.test(lines[at + 1]?.trim() ?? "")) {
    return null;
  }
  const head = cells(lines[at]);
  const columns = cells(lines[at + 1]).map(alignment);
  if (columns.length !== head.length) {
    return null;
  }
  let end = at + 2;
  while (end < lines.length && lines[end].includes("|")) {
    end += 1;
  }
  // A short row stays short: filled up, many of them would be a huge table.
  const row = (tag, texts) => [
    "tr",
    {},
    ...texts.slice(0, columns.length).map((text, index) => [tag, columns[index], ...inline(text)]),
  ];
  const body = lines.slice(at + 2, end).map((line) => row("td", cells(line)));
  const node = ["table", {}, ["thead", {}, row("th", head)], ["tbody", {}, ...body]];
  return { node: ["div", { class: "table" }, node], next: end };
}

function indentOf(line) {
  return line.length - line.trimStart().length;
}

/** The end of the item that starts at `at` with its text at `inner`. */
function itemEnd(lines, at, inner) {
  let end = at + 1;
  for (let next = at + 1; next < lines.length; next += 1) {
    if (lines[next].trim() !== "") {
      if (indentOf(lines[next]) < inner) {
        break;
      }
      end = next + 1;
    }
  }
  return end;
}

function item(lines, depth) {
  const task = TASK.exec(lines[0]);
  if (task) {
    lines[0] = `${task[1] === " " ? "☐" : "☑"} ${lines[0].slice(task[0].length)}`;
  }
  const children = blocks(lines, depth + 1);
  // The first paragraph of an item stands on the line of its mark.
  const [first, ...others] = children;
  return ["li", {}, ...(first[0] === "p" ? first.slice(2) : [first]), ...others];
}

function list(lines, at, depth) {
  const first = ITEM.exec(lines[at]);
  if (!first) {
    return null;
  }
  const ordered = /^\d/.test(first[2]);
  const items = [];
  let next = at;
  for (let found = first; found; found = ITEM.exec(lines[next] ?? "")) {
    if (/^\d/.test(found[2]) !== ordered || found[1].length !== first[1].length) {
      break;
    }
    const inner = found[1].length + found[2].length + Math.min(found[3].length, 4);
    const end = itemEnd(lines, next, found[1].length + 2);
    const rest = lines.slice(next + 1, end).map((line) => line.slice(Math.min(inner, indentOf(line))));
    items.push(item([found[4], ...rest], depth));
    next = end;
    while (next < lines.length && lines[next].trim() === "" && ITEM.test(lines[next + 1] ?? "")) {
      next += 1;
    }
  }
  return { node: [ordered ? "ol" : "ul", {}, ...items], next };
}

function paragraph(lines, at) {
  let end = at + 1;
  const starts = (line) => [FENCE, HEADING, QUOTE, ITEM].some((block) => block.test(line));
  while (end < lines.length && lines[end].trim() !== "" && !starts(lines[end])) {
    end += 1;
  }
  const text = lines.slice(at, end).map((line) => line.trim());
  return { node: ["p", {}, ...inline(text.join(" "))], next: end };
}

const FLAT = [fence, heading, rule, table];
const NESTED = [quote, list];

function readersAt(line, depth) {
  if (line.length > MAX_LINE) {
    return [];
  }
  return depth < MAX_DEPTH ? [...FLAT, ...NESTED] : FLAT;
}

function blocks(lines, depth) {
  const nodes = [];
  let at = 0;
  while (at < lines.length) {
    if (lines[at].trim() === "") {
      at += 1;
      continue;
    }
    let block = null;
    for (const reader of readersAt(lines[at], depth)) {
      block ??= reader(lines, at, depth);
    }
    block ??= paragraph(lines, at);
    nodes.push(block.node);
    at = block.next;
  }
  return nodes;
}

/** The trees of the blocks of `text`. */
export function markdown(text) {
  return blocks(text.replaceAll("\t", "    ").split(/\r?\n/), 0);
}
