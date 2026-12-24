/** What the reader is told about the operation that runs, or the last one. */

import { t } from "./texts.js";

/** What the reader is told about `operation`. */
export function told({ kind, name, state, code, on_github: left }) {
  const texts = [
    t(`operation.${kind}.${state}`, { name }),
    code && t(`operation.code.${code}`),
    // The one on GitHub may be gone, and then no token is right.
    kind === "remove" && code === "token_refused" && t("operation.only_files"),
    left && t("operation.on_github", left),
    // GitHub made the App before it gave the code.
    kind === "connect" && state === "failed" && t("app.left"),
  ];
  return texts.filter(Boolean).join(" ");
}

export function isRunning(operation) {
  return operation?.state === "running";
}

/** The later one of two answers; one from before a start is too old. */
export function latest(known, answer) {
  return (answer?.id ?? 0) < (known?.id ?? 0) ? known : answer;
}

/** Shows in `line` the result of `operation`, or that it runs. */
export function showResult(line, operation) {
  line.hidden = !operation;
  if (operation) {
    line.classList.toggle("failed", operation.state === "failed" || Boolean(operation.code));
    const text = told(operation);
    // A screen reader reads each new text, also when it is the same.
    if (line.textContent !== text) {
      line.textContent = text;
    }
  }
}
