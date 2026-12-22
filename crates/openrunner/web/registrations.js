/** The registrations page: what is registered, adding one and removing one. */

import { get, post, repeat, report } from "./api.js";
import { el, refresh, show } from "./dom.js";
import { registrationRow } from "./jobs.js";
import { errorText, t } from "./texts.js";

const WAIT = 2000;

/** The texts of a new registration that may be left out. */
const OPTIONS = ["name", "labels", "runner_group", "registration", "work"];

const FLAGS = ["replace", "no_default_labels", "ephemeral", "disable_update"];

/** The body of a request with one token, of the kind that `values` names. */
export function requestOf(values) {
  const { kind, token, ...rest } = Object.fromEntries(values);
  const given = Object.entries(rest).filter(([, value]) => value);
  return { ...Object.fromEntries(given), ...(token && { [kind]: token }) };
}

/** What the reader is told about `operation`. */
export function told({ kind, registration, state, code, on_github: left }) {
  const texts = [
    t(`operation.${kind}.${state}`, { name: registration }),
    code && t(`operation.code.${code}`),
    // The one on GitHub may be gone, and then no token is right.
    kind === "remove" && code === "token_refused" && t("operation.only_files"),
    left && t("operation.on_github", left),
  ];
  return texts.filter(Boolean).join(" ");
}

function isRunning(operation) {
  return operation?.state === "running";
}

/** A control: its element and the functions that read and write its value. */
function control(element) {
  const property = element.type === "checkbox" ? "checked" : "value";
  const write = (value) => {
    element[property] = value;
  };
  return { element, read: () => element[property], write };
}

function textInput(id, attributes = {}) {
  return control(el("input", { id, spellcheck: "false", autocomplete: "off", ...attributes }));
}

/**
 * The controls for the kind of the token and the token. The browser must not
 * fill in the password of this page, which would go to GitHub then.
 */
function tokenControls(id, own) {
  const kinds = [
    ["token", t(own)],
    ["pat", t("token.pat")],
  ];
  const items = kinds.map(([value, text]) => el("option", { value }, text));
  const secret = { type: "password", autocomplete: "new-password", required: true };
  return [
    ["kind", control(el("select", { id: `${id}-kind` }, ...items))],
    ["token", textInput(`${id}-token`, secret)],
  ];
}

function readAll(controls) {
  return new Map([...controls].map(([key, { read }]) => [key, read()]));
}

function row(label, about, { element }) {
  const note = about && el("p", { class: "muted" }, t(about));
  const name = el("label", { for: element.id }, t(label));
  return el("div", { class: "setting" }, el("div", {}, name, note), element);
}

function box(label, about, { element }) {
  return el(
    "div",
    { class: "check" },
    el("label", {}, element, t(label)),
    el("p", { class: "muted" }, t(about)),
  );
}

function failureLine() {
  return el("p", { class: "failure", role: "alert", hidden: true });
}

/** Tells in `line` why a request was refused. */
function fail(line, error) {
  if (error.code === "signed_out") {
    report(error);
    return;
  }
  line.textContent = errorText(error.code);
  line.hidden = false;
}

/** The form for a new registration. */
class Addition {
  #started;
  #controls;
  /** The id of the operation that this form started and that still runs. */
  #sent = null;
  #failure = failureLine();
  #button = el("button", { class: "button primary" }, t("registrations.add"));

  /** Calls `started` with the operation that the form starts. */
  constructor(started) {
    this.#started = started;
    const url = { type: "url", required: true, placeholder: "https://github.com/owner/repo" };
    this.#controls = new Map([
      ["url", textInput("add-url", url)],
      ...tokenControls("add", "token.registration"),
      ...OPTIONS.map((key) => [key, textInput(`add-${key}`)]),
      ...FLAGS.map((key) => [key, control(el("input", { id: `add-${key}`, type: "checkbox" }))]),
    ]);
    const made = (key) => this.#controls.get(key);
    const rows = (keys, shape) =>
      keys.map((key) => shape(`add.${key}`, `add.about.${key}`, made(key)));
    this.element = el(
      "form",
      { class: "settings-form", on: { submit: (event) => this.#submit(event) } },
      el("h2", {}, t("registrations.add")),
      row("add.url", "add.about.url", made("url")),
      row("token.kind", "add.about.kind", made("kind")),
      row("token", "token.about", made("token")),
      el(
        "details",
        { class: "options" },
        el("summary", {}, t("registrations.options")),
        ...rows(OPTIONS, row),
        ...rows(FLAGS, box),
      ),
      this.#failure,
      el("div", { class: "settings-buttons" }, this.#button),
    );
  }

  /** What was typed, or null without anything. The token is apart. */
  unsaved() {
    const values = readAll(this.#controls);
    const secret = values.get("token");
    values.delete("token");
    const typed = [...values].some(([key, value]) => value && key !== "kind");
    return typed || secret ? { values, secret, sent: this.#sent } : null;
  }

  /** Puts back what `unsaved` gave. */
  fill({ values, secret, sent }) {
    this.#sent = sent;
    for (const [key, value] of [...values, ["token", secret ?? ""]]) {
      this.#controls.get(key).write(value);
    }
    const options = this.element.querySelector("details");
    options.open = [...OPTIONS, ...FLAGS].some((key) => values.get(key));
  }

  /** Follows the operation; what was typed goes only when it was added. */
  update(operation) {
    this.#button.disabled = isRunning(operation);
    if (operation?.id !== this.#sent || isRunning(operation)) {
      return;
    }
    this.#sent = null;
    if (operation?.state === "done") {
      this.element.reset();
    }
  }

  async #submit(event) {
    event.preventDefault();
    this.#failure.hidden = true;
    this.#button.disabled = true;
    try {
      const body = requestOf(readAll(this.#controls));
      const { operation } = await post("/api/registrations/add", body);
      this.#sent = operation.id;
      this.#started(operation);
    } catch (error) {
      this.#button.disabled = false;
      fail(this.#failure, error);
    }
  }
}

/** Asks for the token and removes the registration; `signal` ends it. */
function askToRemove({ name, busy }, signal, started) {
  const failure = failureLine();
  const local = control(el("input", { type: "checkbox", id: "remove-local" }));
  const controls = new Map(tokenControls("remove", "token.removal"));
  const [kind, token] = ["kind", "token"].map((key) => controls.get(key).element);
  const secret = el(
    "fieldset",
    {},
    el("label", { for: kind.id }, t("token.kind")),
    kind,
    el("label", { for: token.id }, t("token")),
    token,
    el("p", { class: "muted" }, t("remove.about.token")),
  );
  local.element.addEventListener("change", () => {
    secret.disabled = local.read();
  });
  const button = el("button", { class: "button danger" }, t("registrations.remove"));
  const submit = async (event) => {
    event.preventDefault();
    failure.hidden = true;
    button.disabled = true;
    const values = local.read() ? new Map() : readAll(controls);
    const body = { registration: name, local: local.read(), ...requestOf(values) };
    try {
      const { operation } = await post("/api/registrations/remove", body);
      dialog.close();
      started(operation);
    } catch (error) {
      button.disabled = false;
      fail(failure, error);
    }
  };
  const back = () => dialog.close();
  const dialog = el(
    "dialog",
    { class: "ask", "aria-labelledby": "question" },
    el(
      "form",
      { on: { submit } },
      el("p", { id: "question" }, el("strong", {}, t("remove.question", { name }))),
      el("p", {}, t("remove.about")),
      busy && el("p", { class: "notice" }, t("remove.busy")),
      secret,
      box("remove.local", "remove.about.local", local),
      failure,
      el(
        "div",
        { class: "ask-buttons" },
        el("button", { type: "button", class: "button", on: { click: back } }, t("ask.back")),
        button,
      ),
    ),
  );
  dialog.addEventListener("close", () => dialog.remove());
  signal.addEventListener("abort", back, { once: true });
  document.body.append(dialog);
  dialog.showModal();
}

/** The result of the last operation, or that it runs. */
function showResult(line, operation) {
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

/**
 * Shows the registrations and the form with what was typed before, `kept`.
 * Returns the function that gives what is typed and not used, or null.
 */
export function registrationsView(root, signal, kept = null) {
  const result = el("p", { class: "result", role: "status", hidden: true });
  const list = el("div", {});
  let registrations = [];
  let operation = null;

  const ask = (name) => {
    const now = registrations.find((one) => one.name === name);
    askToRemove(now, signal, update);
  };
  const remove = (registration) => {
    const attributes = {
      type: "button",
      class: "button",
      disabled: isRunning(operation),
      "aria-label": t("remove.label", { name: registration.name }),
      on: { click: () => ask(registration.name) },
    };
    return el("button", attributes, t("registrations.remove"));
  };
  const update = (next) => {
    const isNews = isRunning(operation) !== isRunning(next);
    operation = next;
    showResult(result, operation);
    refresh(
      list,
      registrations.length > 0
        ? el("ul", { class: "rows" }, ...registrations.map((one) => registrationRow(one, remove(one))))
        : el("p", { class: "empty" }, t("registrations.none")),
    );
    form.update(operation);
    if (isNews) {
      result.scrollIntoView({ block: "nearest" });
    }
  };
  const form = new Addition(update);
  if (kept) {
    form.fill(kept);
  }

  repeat(signal, WAIT, async () => {
    const [status, answer] = await Promise.all([
      get("/api/status", signal),
      get("/api/operation", signal),
    ]);
    registrations = status.registrations;
    // An answer from before the start of the operation is too old.
    const isOld = (answer.operation?.id ?? 0) < (operation?.id ?? 0);
    update(isOld ? operation : answer.operation);
    if (!root.contains(list)) {
      show(root, el("h1", {}, t("menu.registrations")), result, list, form.element);
    }
  });
  return () => form.unsaved();
}
