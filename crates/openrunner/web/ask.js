/** Asks the reader before something that cannot be taken back. */

import { el } from "./dom.js";
import { t } from "./texts.js";

/**
 * Resolves to whether the reader chose `action`. The way back has the focus
 * first; Escape takes it too, and so does `signal`.
 */
export function ask(question, action, signal) {
  return new Promise((resolve) => {
    const button = (kind, text, answer) =>
      el("button", { type: "button", class: kind, on: { click: () => dialog.close(answer) } }, text);
    const dialog = el(
      "dialog",
      { class: "ask", "aria-labelledby": "question" },
      el("p", { id: "question" }, question),
      el(
        "div",
        { class: "ask-buttons" },
        button("button", t("ask.back"), ""),
        button("button danger", action, "yes"),
      ),
    );
    dialog.addEventListener("close", () => {
      dialog.remove();
      resolve(dialog.returnValue === "yes");
    });
    signal.addEventListener("abort", () => dialog.close(""), { once: true });
    document.body.append(dialog);
    dialog.showModal();
  });
}
