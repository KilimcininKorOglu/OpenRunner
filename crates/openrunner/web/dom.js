/** Builds elements. A text is only ever added as text, never as markup. */

const SVG = "http://www.w3.org/2000/svg";

/** The strokes of each icon in a box of 16 by 16. */
const ICONS = {
  check: "M4 8.5l2.7 2.7L12 5.8",
  cross: "M5 5l6 6M11 5l-6 6",
  dash: "M4.5 8h7",
  ring: "M8 1.8a6.2 6.2 0 1 0 6.2 6.2",
  mark: "M8 4.2v4.6M8 11.4v.4",
  chevron: "M6 4l4 4-4 4",
  menu: "M2.5 4.5h11M2.5 8h11M2.5 11.5h11",
};

function setAttribute(element, name, value) {
  if (name === "on") {
    for (const [event, listener] of Object.entries(value)) {
      element.addEventListener(event, listener);
    }
  } else if (value !== null && value !== undefined && value !== false) {
    element.setAttribute(name, value === true ? "" : value);
  }
}

/**
 * Makes an element. `attributes.on` holds the event listeners; a child is a
 * node, a text or nothing.
 */
export function el(tag, attributes = {}, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) {
    setAttribute(element, name, value);
  }
  element.append(...children.flat().filter((child) => child || child === 0));
  return element;
}

/** Makes the elements of a tree of `[tag, attributes, ...children]` and texts. */
export function build(tree) {
  if (typeof tree === "string") {
    return document.createTextNode(tree);
  }
  const [tag, attributes, ...children] = tree;
  return el(tag, attributes, ...children.map(build));
}

/** An icon that only decorates the text beside it. */
export function icon(name) {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("class", `icon icon-${name}`);
  const path = document.createElementNS(SVG, "path");
  path.setAttribute("d", ICONS[name]);
  svg.append(path);
  return svg;
}

/**
 * Replaces what `container` shows and keeps the focus on the link that had
 * it.
 */
export function show(container, ...children) {
  const focused = container.contains(document.activeElement)
    ? document.activeElement.getAttribute("href")
    : null;
  container.replaceChildren(...children.flat().filter(Boolean));
  if (focused) {
    container.querySelector(`a[href="${CSS.escape(focused)}"]`)?.focus();
  }
}

/** Shows `children`, unless `container` looks like them already. */
export function refresh(container, ...children) {
  const next = el("div", {}, ...children.flat().filter(Boolean));
  if (next.innerHTML !== container.innerHTML) {
    show(container, ...next.childNodes);
  }
}
