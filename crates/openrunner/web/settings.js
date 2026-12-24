/** The settings page: the values of the config file and of each registration. */

import { get, put, repeat, report } from "./api.js";
import { ask } from "./ask.js";
import { el, show } from "./dom.js";
import { errorText, t } from "./texts.js";

const WAIT = 3000;

/** When a setting holds and the heading for it, in the order of the page. */
const GROUPS = [
  ["new_jobs", "settings.new_jobs"],
  ["at_once", "settings.at_once"],
  ["restart", "settings.after_restart"],
  ["next_command", "settings.next_command"],
];

/** The values that a registration can have of its own. */
const FIELDS = ["execution_mode", "cpus", "memory", "cache_server", "extra_env"];

/** The kinds that the server takes as a number. */
const NUMBERS = ["days", "count"];

/** What a control holds, as the server takes it. */
function typed(kind, value) {
  if (!NUMBERS.includes(kind)) {
    return value;
  }
  // An empty text is no number; the server names the setting then.
  return value === "" ? null : Number(value);
}

/** Whether both are the same value; the order of names has no meaning. */
function isSame(one, other) {
  const plain = (value) => JSON.stringify(Array.isArray(value) ? [...value].sort() : value);
  return plain(one) === plain(other);
}

function fieldsOf(view, registration, values) {
  return FIELDS.filter((field) => !view.registrations_locked.includes(field))
    .map((field) => [field, values.get(field) || null])
    .filter(([field, value]) => value !== registration[field]);
}

/**
 * What the reader changed in `view`, as the server takes it: only the values
 * that differ, since the file gets each value that is named. `settings` maps
 * a key to the value of its control, and `registrations` a name to a map of
 * its values.
 */
export function changeOf(view, { settings, registrations }) {
  const changed = view.settings
    .filter(({ locked }) => !locked)
    .map(({ key, kind, value }) => [key, value, typed(kind, settings.get(key))])
    .filter(([, value, next]) => !isSame(value, next))
    .map(([key, , next]) => [key, next]);
  const own = view.registrations
    .map((one) => [one.name, fieldsOf(view, one, registrations.get(one.name))])
    .filter(([, fields]) => fields.length > 0)
    .map(([name, fields]) => [name, Object.fromEntries(fields)]);
  return {
    revision: view.revision,
    settings: Object.fromEntries(changed),
    registrations: Object.fromEntries(own),
  };
}

function isEmpty({ settings, registrations }) {
  return Object.keys(settings).length + Object.keys(registrations).length === 0;
}

/**
 * The state to show what was typed on. After another change of the file this
 * is the old state, so that the server refuses to save over that change.
 */
export function stateFor(view, kept) {
  return kept && kept.view.revision !== view.revision ? kept.view : view;
}

/** The questions before a change that can close this page to the reader. */
export function risksOf({ settings }) {
  return [
    "web_url" in settings && "settings.ask.web_url",
    settings.web_listen === "" && "settings.ask.web_listen",
  ].filter(Boolean);
}

/** A control: its element and the functions that read and write its value. */
function control(element) {
  const write = (value) => {
    element.value = value;
  };
  return { element, read: () => element.value, write };
}

function readAll(controls) {
  return new Map([...controls].map(([key, { read }]) => [key, read()]));
}

/** Writes the values that have a control. */
function writeAll(controls, values) {
  for (const [key, value] of values) {
    controls.get(key)?.write(value);
  }
}

function choice(id, value, options, disabled) {
  const items = options.map(([name, text]) =>
    el("option", { value: name, selected: name === value }, text),
  );
  return control(el("select", { id, disabled }, ...items));
}

function onOrOff(id, value, disabled) {
  const element = el("input", { id, type: "checkbox", checked: value, disabled });
  const write = (isOn) => {
    element.checked = isOn;
  };
  return { element, read: () => element.checked, write };
}

/** A box for each registration of which `chosen` can hold the name. */
function names(id, chosen, registrations, disabled) {
  const boxes = registrations.map(({ name }) =>
    el("input", { type: "checkbox", value: name, checked: chosen.includes(name), disabled }),
  );
  const labels = boxes.map((box) => el("label", {}, box, box.value));
  const element = el(
    "div",
    { id, class: "names", role: "group", "aria-labelledby": `${id}-name`, tabindex: "-1" },
    ...(labels.length > 0 ? labels : [el("span", { class: "muted" }, t("settings.no_names"))]),
  );
  const read = () => boxes.filter((box) => box.checked).map((box) => box.value);
  const write = (values) => {
    for (const box of boxes) {
      box.checked = values.includes(box.value);
    }
  };
  return { element, read, write };
}

function settingControl(id, { kind, value, locked }, registrations) {
  if (kind.choice) {
    const options = kind.choice.map((name) => [name, name]);
    return choice(id, value, options, locked);
  }
  if (kind === "names") {
    return names(id, value, registrations, locked);
  }
  if (kind === "switch") {
    return onOrOff(id, value, locked);
  }
  const type = NUMBERS.includes(kind) ? "number" : "text";
  return control(el("input", { id, type, value, disabled: locked, spellcheck: "false" }));
}

/** The environment variables of a registration, a line for each. */
function variables(id, value, disabled) {
  const attributes = { id, disabled, rows: "3", placeholder: "NAME=value", spellcheck: "false" };
  return control(el("textarea", attributes, value));
}

/** The control for one value of a registration. */
function fieldControl(id, field, value, disabled, choices) {
  if (field === "extra_env") {
    return variables(id, value, disabled);
  }
  if (choices) {
    const options = choices.map((name) => [name, name]);
    return choice(id, value, [["", t("settings.default")], ...options], disabled);
  }
  const placeholder = t("settings.no_limit");
  return control(el("input", { id, value, disabled, placeholder, spellcheck: "false" }));
}

function lockNote(locked) {
  return locked && el("p", { class: "muted" }, t("settings.locked"));
}

function settingRow(id, { key, kind, locked }, { element }) {
  const name = el("code", {}, key);
  const text = t(`settings.about.${key}`);
  const about = text && el("p", { class: "muted" }, text);
  // The group of boxes is no single control that a label could name.
  const label =
    kind === "names"
      ? el("span", { id: `${id}-name` }, name)
      : el("label", { for: id }, name);
  return el("div", { class: "setting" }, el("div", {}, label, about, lockNote(locked)), element);
}

/** The form for one state of the settings. */
class Form {
  #view;
  #page;
  #settings = new Map();
  #registrations = new Map();
  #failure = el("p", { class: "failure", role: "alert", hidden: true });
  #done = el("p", { role: "status" });
  #again = el(
    "button",
    { type: "button", class: "button", hidden: true, on: { click: () => this.#page.load() } },
    t("settings.reload"),
  );
  #button = el("button", { class: "button primary" }, t("settings.save"));

  /** `page` shows another state and ends the questions with its signal. */
  constructor(view, page) {
    this.#view = view;
    this.#page = page;
    const buttons = el("div", { class: "settings-buttons" }, this.#button, this.#again, this.#done);
    this.element = el(
      "form",
      {
        class: "settings-form",
        autocomplete: "off",
        novalidate: true,
        on: { submit: (event) => this.#save(event) },
      },
      !view.writable && el("p", { class: "notice" }, t("error.read_only")),
      this.#restart(),
      el(
        "fieldset",
        { class: "settings", disabled: !view.writable },
        ...GROUPS.map(([applies, heading]) => this.#group(applies, heading)),
        el("h2", {}, t("settings.registrations")),
        ...this.#own(),
        this.#failure,
        view.writable && buttons,
      ),
    );
  }

  /** Tells that this state is the saved one. */
  saved() {
    this.#button.focus({ preventScroll: true });
    this.#done.textContent = t("settings.saved");
  }

  /** What was typed and the state it was typed on, or null without a change. */
  unsaved() {
    const values = this.#values();
    return isEmpty(changeOf(this.#view, values)) ? null : { view: this.#view, values };
  }

  /** Puts back what `unsaved` gave. */
  fill({ settings, registrations }) {
    writeAll(this.#settings, settings);
    for (const [name, values] of registrations) {
      writeAll(this.#registrations.get(name) ?? new Map(), values);
    }
  }

  #restart() {
    const waiting = this.#view.needs_restart;
    const text = () => t("settings.restart", { names: waiting.join(", ") });
    const link = () => el("a", { href: "#/system" }, t("restart.title"));
    return waiting.length > 0 && el("p", { class: "notice" }, text(), " ", link());
  }

  #group(applies, heading) {
    const rows = this.#view.settings
      .filter((setting) => setting.applies === applies)
      .map((setting) => {
        const id = `setting-${setting.key}`;
        const made = settingControl(id, setting, this.#view.registrations);
        this.#settings.set(setting.key, made);
        return settingRow(id, setting, made);
      });
    return rows.length > 0 ? [el("h2", {}, t(heading)), ...rows] : [];
  }

  /** The values of each registration. */
  #own() {
    const { registrations } = this.#view;
    return registrations.length > 0
      ? registrations.map((registration, index) => this.#registration(registration, index))
      : [el("p", { class: "empty" }, t("status.none"))];
  }

  #registration(registration, index) {
    const mode = this.#view.settings.find(({ key }) => key === "execution_mode");
    const choices = { execution_mode: mode.kind.choice, cache_server: ["true", "false"] };
    const controls = new Map();
    const labels = FIELDS.map((field) => {
      const id = `registration-${index}-${field}`;
      const value = registration[field] ?? "";
      const disabled = this.#view.registrations_locked.includes(field);
      const made = fieldControl(id, field, value, disabled, choices[field]);
      controls.set(field, made);
      const about = field === "extra_env" && el("p", { class: "muted" }, t("settings.extra_env"));
      const label = el("label", { for: id }, el("code", {}, field));
      return el("div", { class: about && "wide" }, label, about, made.element);
    });
    this.#registrations.set(registration.name, controls);
    return el(
      "fieldset",
      { class: "registration" },
      el("legend", {}, registration.name),
      ...labels,
      lockNote(this.#view.registrations_locked.length > 0),
    );
  }

  #values() {
    const own = [...this.#registrations].map(([name, controls]) => [name, readAll(controls)]);
    return { settings: readAll(this.#settings), registrations: new Map(own) };
  }

  async #save(event) {
    event.preventDefault();
    this.#failure.hidden = true;
    this.#again.hidden = true;
    this.#done.textContent = "";
    const change = changeOf(this.#view, this.#values());
    if (isEmpty(change)) {
      this.#done.textContent = t("settings.same");
      return;
    }
    const risks = risksOf(change).map((key) => t(key));
    if (risks.length > 0 && !(await ask(risks.join(" "), t("settings.save"), this.#page.signal))) {
      return;
    }
    this.#button.disabled = true;
    try {
      this.#page.show(await put("/api/settings", change)).saved();
    } catch (error) {
      this.#fail(error);
    }
    this.#button.disabled = false;
  }

  #fail(error) {
    if (error.code === "signed_out") {
      report(error);
      return;
    }
    this.#failure.textContent = errorText(error.code, error.key);
    this.#failure.hidden = false;
    // What was typed stays; the state it was typed on is gone for good.
    this.#again.hidden = error.code !== "file_changed";
    this.#settings.get(error.key)?.element.focus();
  }
}

/**
 * Shows the settings with what was typed before, `kept`. Returns the function
 * that gives what is typed and not saved, or null.
 */
export function settingsView(root, signal, kept = null) {
  const box = el("div", {});
  let form = null;
  const page = {
    signal,
    show(view) {
      form = new Form(view, page);
      show(box, form.element);
      return form;
    },
    /** Shows the state of the server; only what was typed in `typed` stays. */
    load(typed = null) {
      repeat(signal, WAIT, async () => {
        const next = page.show(stateFor(await get("/api/settings", signal), typed));
        if (typed) {
          next.fill(typed.values);
        }
        return false;
      });
    },
  };
  show(root, el("h1", {}, t("menu.settings")), box);
  page.load(kept);
  return () => (form ? form.unsaved() : kept);
}
