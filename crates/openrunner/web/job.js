/** One job: what it is, its steps with their logs, and their summaries. */

import { get, repeat } from "./api.js";
import { build, el, icon, refresh, show } from "./dom.js";
import { facts, stateIcon, stateOf, took } from "./jobs.js";
import { showLog } from "./log.js";
import { markdown } from "./markdown.js";
import { dateTime, t } from "./texts.js";

const WAIT = 2000;

/** The address of the run; none unless its parts have their right form. */
export function runAddress(record) {
  const repository = /^[\w.-]+\/[\w.-]+$/.test(record.repository);
  const run = /^\d+$/.test(record.run_id);
  return repository && run
    ? `https://github.com/${record.repository}/actions/runs/${record.run_id}`
    : null;
}

function stepState(step, running) {
  if (step.conclusion) {
    return step.conclusion;
  }
  if (!running) {
    return "cut";
  }
  return step.status === "in_progress" ? "running" : "pending";
}

/** A step that opens to its log and its summary. */
class StepRow {
  /** The address of what the job and the step have, by its kind. */
  #address;
  /** Ends the calls of the page. */
  #page;
  #state = null;
  /** Ends the calls of the step; none while it is closed. */
  #open = null;
  /** Whether the reader opened or closed it. */
  #chosen = false;
  #hasSummary = false;
  #button;
  #icon = el("span", { class: "state" });
  #name = el("span", { class: "step-name" });
  #time = el("span", { class: "muted" });
  #body = el("div", { class: "step-body", hidden: true });

  constructor(job, id, page) {
    this.#address = (kind) => `/api/jobs/${job}/${kind}/${encodeURIComponent(id)}`;
    this.#page = page;
    const click = () => {
      this.#chosen = true;
      this.#toggle(this.#open === null);
    };
    this.#button = el(
      "button",
      { type: "button", class: "step-head", "aria-expanded": "false", on: { click } },
      icon("chevron"),
      this.#icon,
      this.#name,
      this.#time,
    );
    this.element = el("li", { class: "step" }, this.#button, this.#body);
  }

  update(step, running, hasSummary) {
    const state = stepState(step, running);
    this.#name.textContent = step.name;
    this.#time.textContent = took(step, running) ?? "";
    if (state !== this.#state) {
      this.#state = state;
      this.#icon.replaceChildren(stateIcon(state));
      this.#follow();
    }
    if (hasSummary && !this.#hasSummary) {
      this.#hasSummary = true;
      this.#showSummary();
    }
  }

  /** Opens the step that runs or failed, unless the reader chose. */
  #follow() {
    if (!this.#chosen && this.#state !== "pending") {
      this.#toggle(["running", "failure", "cut"].includes(this.#state));
    }
  }

  #toggle(open) {
    if (open === (this.#open !== null)) {
      return;
    }
    this.#button.setAttribute("aria-expanded", String(open));
    this.#body.hidden = !open;
    if (!open) {
      this.#open.abort();
      this.#open = null;
      this.#body.replaceChildren();
      return;
    }
    this.#open = new AbortController();
    const log = el("div", { class: "log" });
    this.#body.append(log);
    const runs = () => ["running", "pending"].includes(this.#state);
    showLog(log, this.#address("logs"), this.#signal(), { ended: () => !runs(), follows: runs });
    this.#showSummary();
  }

  /** Ends with the step or with the page. */
  #signal() {
    return AbortSignal.any([this.#open.signal, this.#page]);
  }

  #showSummary() {
    if (!this.#hasSummary || this.#open === null) {
      return;
    }
    const text = el("div", { class: "markdown" });
    this.#body.append(el("section", { class: "summary" }, el("h3", {}, t("log.summary")), text));
    const signal = this.#signal();
    repeat(signal, WAIT, async () => {
      const summary = await get(this.#address("summaries"), signal);
      text.replaceChildren(...markdown(summary.text).map(build));
      return false;
    });
  }
}

function about(job) {
  const record = job.record;
  const run = [record.workflow, record.run_number && `#${record.run_number}`];
  return facts([
    ["job.repository", record.repository],
    ["job.workflow", run.filter(Boolean).join(" ")],
    ["job.attempt", record.run_attempt === "1" ? null : record.run_attempt],
    ["job.event", record.event],
    ["job.ref", record.ref.replace(/^refs\/(heads|tags)\//, "")],
    ["job.commit", record.sha.slice(0, 7)],
    ["job.registration", record.registration],
    ["job.started", dateTime(record.started_at)],
    ["job.duration", took(record, job.running)],
  ]);
}

function head(job) {
  const state = stateOf(job);
  if (!job.record) {
    return [
      el("h1", {}, stateIcon(state), job.id),
      !job.running && el("p", { class: "empty" }, t("job.unreadable")),
    ];
  }
  const address = runAddress(job.record);
  const errors = job.record.errors.map((error) => el("li", {}, error));
  return [
    el("h1", {}, stateIcon(state), job.record.name),
    el(
      "p",
      { class: "muted" },
      t(`state.${state}`),
      address && " · ",
      address &&
        el("a", { href: address, target: "_blank", rel: "noopener noreferrer" }, t("job.github")),
    ),
    about(job),
    errors.length > 0 &&
      el("section", { class: "errors" }, el("h2", {}, t("job.errors")), el("ul", {}, ...errors)),
  ];
}

/** The job `id`; null when the history does not have it. */
async function read(id, signal) {
  try {
    return await get(`/api/jobs/${id}`, signal);
  } catch (error) {
    if (error.code === "not_found") {
      return null;
    }
    throw error;
  }
}

/** The rows of the steps of one job in `list`. */
class Steps {
  #list;
  #rows = new Map();
  #signal;

  constructor(list, signal) {
    this.#list = list;
    this.#signal = signal;
  }

  update(job) {
    for (const [index, step] of (job.record?.steps ?? []).entries()) {
      const row = this.#row(job.id, step.id);
      // Only a step that is new or has moved, since a move takes the focus.
      const there = this.#list.children[index] ?? null;
      if (there !== row.element) {
        this.#list.insertBefore(row.element, there);
      }
      row.update(step, job.running, job.summaries.includes(step.id));
    }
  }

  #row(job, step) {
    if (!this.#rows.has(step)) {
      this.#rows.set(step, new StepRow(job, step, this.#signal));
    }
    return this.#rows.get(step);
  }
}

export function jobView(root, signal, id) {
  const top = el("header", { class: "job-head" });
  const list = el("ol", { class: "steps" });
  const times = el("input", {
    type: "checkbox",
    on: { change: () => list.classList.toggle("with-times", times.checked) },
  });
  const bar = el(
    "div",
    { class: "steps-bar" },
    el("h2", {}, t("job.steps")),
    el("label", {}, times, t("log.times")),
  );
  const steps = new Steps(list, signal);
  repeat(signal, WAIT, async () => {
    const job = await read(id, signal);
    if (job === null) {
      show(root, el("h1", {}, t("menu.jobs")), el("p", { class: "empty" }, t("job.missing")));
      return false;
    }
    if (!root.contains(top)) {
      show(root, top, bar, list);
    }
    refresh(top, ...head(job));
    steps.update(job);
    return job.running;
  });
}
