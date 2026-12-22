/** The system page: what the service runs on, its update and its restart. */

import { get, post, repeat } from "./api.js";
import { ask } from "./ask.js";
import { el, refresh, show } from "./dom.js";
import { serviceFacts } from "./jobs.js";
import { isRunning, latest, showResult } from "./operation.js";
import { errorText, t } from "./texts.js";

const WAIT = 3000;

/** What the reader is told about a restart in this state of the service. */
function aboutRestart(status) {
  if (status.restarting) {
    return "restart.waiting";
  }
  return status.can_restart ? "restart.about" : "restart.impossible";
}

/**
 * What the reader is told about a new version in this state of the service;
 * null when the result of the last `update` says it all.
 */
export function aboutUpdate(status, update) {
  if (update && update.state !== "failed") {
    return null;
  }
  if (!status.new_version) {
    return "update.none";
  }
  return status.can_update ? "update.about" : "update.impossible";
}

/** Something that the service does after a question to the reader. */
class Action {
  #signal;
  #word;
  #run;
  /** The names of the registrations that run a job. */
  #busy = [];
  #values = {};
  #about = el("p", {});
  #button;
  #failure = el("p", { class: "failure", role: "alert", hidden: true });

  /**
   * The keys of the texts start with `word`, and `kind` is the look of the
   * button. `run` starts the action; `more` is shown below it.
   */
  constructor(signal, word, kind, run, ...more) {
    this.#signal = signal;
    this.#word = word;
    this.#run = run;
    const on = { click: () => this.#ask() };
    this.#button = el("button", { type: "button", class: `button ${kind}`, on }, t(word));
    this.element = el(
      "section",
      { class: "action" },
      el("h2", {}, t(`${word}.title`)),
      this.#about,
      this.#button,
      this.#failure,
      ...more,
    );
  }

  /** Shows the text `about`, if any, and the button only when `isOpen`. */
  tell(about, isOpen, values = {}) {
    this.#values = values;
    this.#about.hidden = !about;
    this.#about.textContent = about ? t(about, values) : "";
    this.#button.hidden = !isOpen;
    if (!isOpen) {
      this.#failure.hidden = true;
    }
  }

  /** Keeps which of `registrations` run a job, for the question. */
  follow(registrations) {
    this.#busy = registrations.filter(({ busy }) => busy).map(({ name }) => name);
  }

  async #ask() {
    const running = this.#busy.length > 0 && t("restart.busy", { names: this.#busy.join(", ") });
    const question = [t(`${this.#word}.question`, this.#values), running].filter(Boolean).join(" ");
    if (!(await ask(question, t(this.#word), this.#signal))) {
      return;
    }
    this.#failure.hidden = true;
    this.#button.disabled = true;
    try {
      await this.#run();
    } catch (error) {
      this.#failure.textContent = errorText(error.code, error.key);
      this.#failure.hidden = false;
    }
    this.#button.disabled = false;
  }
}

export function systemView(root, signal) {
  const info = el("div", {});
  const result = el("p", { class: "result", role: "status", hidden: true });
  let status = null;
  let operation = null;

  const restart = new Action(signal, "restart", "danger", async () => {
    await post("/api/restart", {});
    restart.tell("restart.waiting", false);
  });
  const update = new Action(
    signal,
    "update",
    "primary",
    async () => follow((await post("/api/update", {})).operation),
    result,
  );
  const follow = (answer) => {
    operation = latest(operation, answer);
    const last = operation?.kind === "update" ? operation : null;
    showResult(result, last);
    const isFree = !status.restarting && !isRunning(operation) && last?.state !== "done";
    const isOpen = isFree && Boolean(status.new_version) && status.can_update;
    update.tell(aboutUpdate(status, last), isOpen, { version: status.new_version });
  };

  repeat(signal, WAIT, async () => {
    const [now, answer] = await Promise.all([
      get("/api/status", signal),
      get("/api/operation", signal),
    ]);
    status = now;
    refresh(info, serviceFacts(status));
    [update, restart].forEach((action) => action.follow(status.registrations));
    follow(answer.operation);
    restart.tell(aboutRestart(status), !status.restarting && status.can_restart);
    if (!root.contains(info)) {
      show(root, el("h1", {}, t("menu.system")), info, update.element, restart.element);
    }
  });
}
