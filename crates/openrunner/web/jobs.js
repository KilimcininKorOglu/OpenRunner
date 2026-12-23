/** The status page and the list of the jobs. */

import { get, repeat } from "./api.js";
import { el, icon, refresh } from "./dom.js";
import { dateTime, duration, t } from "./texts.js";

const WAIT = 3000;

/** The jobs that the status page shows. */
const RECENT = 8;

/** The milliseconds that the icon of a running job takes for one turn. */
const TURN = 1200;

const STATE_ICONS = {
  success: "check",
  failure: "cross",
  abandoned: "cross",
  cancelled: "dash",
  skipped: "dash",
  running: "ring",
  pending: "ring",
  cut: "mark",
  unreadable: "mark",
};

/** How a job ended, or what it does. */
export function stateOf(job) {
  if (job.record?.conclusion) {
    return job.record.conclusion;
  }
  if (job.running) {
    return "running";
  }
  return job.record ? "cut" : "unreadable";
}

/** The icon of a state; its name is there for screen readers and on hover. */
export function stateIcon(state) {
  const name = t(`state.${state}`);
  const shape = icon(STATE_ICONS[state]);
  if (state === "running") {
    // A new icon turns on from where the one before it was.
    shape.style.animationDelay = `-${Date.now() % TURN}ms`;
  }
  return el(
    "span",
    { class: `state state-${state}`, role: "img", "aria-label": name, title: name },
    shape,
  );
}

/** The time a record took until its end, or until now while it runs. */
export function took(record, running) {
  const end = record.finished_at ?? (running ? new Date() : null);
  return record.started_at && end ? duration(record.started_at, end) : null;
}

function jobRow(job) {
  const record = job.record;
  const run = record && [record.workflow, record.run_number && `#${record.run_number}`];
  const about = record
    ? [record.repository, run.filter(Boolean).join(" "), record.event, record.registration]
    : [t("job.unreadable")];
  return el(
    "li",
    { class: "job-row" },
    stateIcon(stateOf(job)),
    el(
      "div",
      { class: "job-main" },
      el("a", { href: `#/jobs/${job.id}` }, record?.name || job.id),
      el("p", { class: "muted" }, about.filter(Boolean).join(" · ")),
    ),
    record &&
      el(
        "div",
        { class: "job-time muted" },
        el("time", { datetime: record.started_at }, dateTime(record.started_at)),
        el("span", {}, took(record, job.running)),
      ),
  );
}

function jobList(jobs) {
  return jobs.length === 0
    ? el("p", { class: "empty" }, t("jobs.none"))
    : el("ul", { class: "rows" }, ...jobs.map(jobRow));
}

/** A registration and what it does, with `actions` at the end. */
export function registrationRow(registration, ...actions) {
  const job = registration.job
    ? el("a", { href: `#/jobs/${registration.job}` }, t("status.job"))
    : t(registration.busy ? "status.job" : "status.idle");
  return el(
    "li",
    { class: "registration-row" },
    el("span", { class: `dot dot-${registration.link}`, "aria-hidden": "true" }),
    el(
      "div",
      { class: "job-main" },
      el("strong", {}, registration.name),
      el("p", { class: "muted" }, t(`link.${registration.link}`)),
    ),
    registration.link === "connected" && el("span", { class: "muted" }, job),
    ...actions,
  );
}

export function facts(pairs) {
  const known = pairs.filter(([, value]) => value);
  return el(
    "dl",
    { class: "facts" },
    ...known.map(([key, value]) => el("div", {}, el("dt", {}, t(key)), el("dd", {}, value))),
  );
}

/** What the service is and what it runs on. */
export function serviceFacts(status) {
  return facts([
    ["status.machine", status.machine],
    ["status.version", status.version],
    ["status.system", `${status.os} ${status.architecture}`],
    ["status.started", dateTime(status.started_at)],
  ]);
}

function registrationList(registrations) {
  return registrations.length === 0
    ? el("p", { class: "empty" }, t("status.none"))
    : el("ul", { class: "rows" }, ...registrations.map((one) => registrationRow(one)));
}

/** Tells that there is a new version, and where it can be installed. */
function updateNotice({ new_version: version, restarting }) {
  if (!version || restarting) {
    return null;
  }
  const link = el("a", { href: "#/system" }, t("update.open"));
  return el("p", { class: "notice" }, t("update.available", { version }), " ", link);
}

export function statusView(root, signal) {
  repeat(signal, WAIT, async () => {
    const [status, page] = await Promise.all([
      get("/api/status", signal),
      get("/api/jobs?page=1", signal),
    ]);
    refresh(
      root,
      el("h1", {}, t("menu.status")),
      status.restarting && el("p", { class: "notice" }, t("restart.waiting")),
      status.hold && el("p", { class: "notice" }, t(`hold.${status.hold.reason}`, status.hold)),
      updateNotice(status),
      serviceFacts(status),
      el("h2", {}, t("status.registrations")),
      registrationList(status.registrations),
      el("h2", {}, t("status.recent")),
      jobList(page.jobs.slice(0, RECENT)),
      page.total > RECENT && el("p", {}, el("a", { href: "#/jobs" }, t("status.all"))),
    );
  });
}

function pager(page) {
  const pages = Math.ceil(page.total / page.page_size);
  if (pages <= 1 && page.page === 1) {
    return null;
  }
  const link = (number, key, there) =>
    there ? el("a", { class: "button", href: `#/jobs?page=${number}` }, t(key)) : null;
  return el(
    "nav",
    { class: "pager", "aria-label": t("jobs.pages") },
    link(page.page - 1, "jobs.newer", page.page > 1),
    el("span", { class: "muted" }, t("jobs.page", { page: page.page, pages })),
    link(page.page + 1, "jobs.older", page.page < pages),
  );
}

export function jobsView(root, signal, number) {
  repeat(signal, WAIT, async () => {
    const page = await get(`/api/jobs?page=${number}`, signal);
    refresh(root, el("h1", {}, t("menu.jobs")), jobList(page.jobs), pager(page));
  });
}
