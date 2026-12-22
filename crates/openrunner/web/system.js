/** The system page: what the service runs on, and its restart. */

import { get, post, repeat } from "./api.js";
import { ask } from "./ask.js";
import { el, refresh, show } from "./dom.js";
import { serviceFacts } from "./jobs.js";
import { errorText, t } from "./texts.js";

const WAIT = 3000;

/** What the reader is told about a restart in this state of the service. */
function about(status) {
  if (status.restarting) {
    return "restart.waiting";
  }
  return status.can_restart ? "restart.about" : "restart.impossible";
}

/** Restarts the service. */
class Restart {
  #signal;
  /** The names of the registrations that run a job. */
  #busy = [];
  #about = el("p", {});
  #button = el(
    "button",
    { type: "button", class: "button danger", on: { click: () => this.#ask() } },
    t("restart"),
  );
  #failure = el("p", { class: "failure", role: "alert", hidden: true });

  constructor(signal) {
    this.#signal = signal;
    this.element = el(
      "section",
      { class: "action" },
      el("h2", {}, t("restart.title")),
      this.#about,
      this.#button,
      this.#failure,
    );
  }

  update(status) {
    this.#busy = status.registrations.filter(({ busy }) => busy).map(({ name }) => name);
    this.#about.textContent = t(about(status));
    this.#button.hidden = status.restarting || !status.can_restart;
    if (status.restarting) {
      this.#failure.hidden = true;
    }
  }

  async #ask() {
    const running = this.#busy.length > 0 && t("restart.busy", { names: this.#busy.join(", ") });
    const question = [t("restart.question"), running].filter(Boolean).join(" ");
    if (!(await ask(question, t("restart"), this.#signal))) {
      return;
    }
    this.#failure.hidden = true;
    this.#button.disabled = true;
    try {
      await post("/api/restart", {});
      this.#about.textContent = t("restart.waiting");
      this.#button.hidden = true;
    } catch (error) {
      this.#failure.textContent = errorText(error.code, error.key);
      this.#failure.hidden = false;
    }
    this.#button.disabled = false;
  }
}

export function systemView(root, signal) {
  const info = el("div", {});
  const restart = new Restart(signal);
  repeat(signal, WAIT, async () => {
    const status = await get("/api/status", signal);
    refresh(info, serviceFacts(status));
    restart.update(status);
    if (!root.contains(info)) {
      show(root, el("h1", {}, t("menu.system")), info, restart.element);
    }
  });
}
