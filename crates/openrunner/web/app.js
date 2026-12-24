/** The frame of the page: the login, the menu and the choice of the view. */

import { get, post } from "./api.js";
import { ask } from "./ask.js";
import { el, icon, show } from "./dom.js";
import { answerOf } from "./github_app.js";
import { jobView } from "./job.js";
import { jobsView, statusView } from "./jobs.js";
import { registrationsView } from "./registrations.js";
import { settingsView } from "./settings.js";
import { systemView } from "./system.js";
import { errorText, language, t } from "./texts.js";

const MENU = [
  ["#/", "menu.status"],
  ["#/jobs", "menu.jobs"],
  ["#/registrations", "menu.registrations"],
  ["#/settings", "menu.settings"],
  ["#/system", "menu.system"],
];

/** The answer of GitHub is given again each 2 s, for 5 minutes at most. */
const ANSWER_WAIT = 2000;
const ANSWER_TRIES = 150;

const app = document.getElementById("app");
const notice = el("p", { class: "notice", role: "alert", hidden: true });

/** Ends the calls of the view that is shown. */
let view = new AbortController();
/** Draws the page again after the language has changed. */
let draw = start;
/**
 * Gives what the reader typed in the view and did not save, or null. It
 * outlives the end of the session, so that the next login finds it.
 */
let unsaved = () => null;
/** The section of the view that `unsaved` is about. */
let unsavedSection = "";
/**
 * What GitHub sent the browser back with after it registered an App. The
 * code in it is a secret, so the address loses it at once.
 */
let created = answerOf(location.search);
/** A text that the notice shows until the reader goes to another view. */
let lasting = null;
if (created) {
  history.replaceState(null, "", `${location.pathname}#/registrations`);
}

function say(text) {
  notice.textContent = text ?? "";
  notice.hidden = !text;
}

/** Resolves to whether the view can go: nothing is lost or the reader agrees. */
async function canLeave() {
  return !unsaved() || ask(t("settings.ask.leave"), t("settings.leave"), view.signal);
}

window.addEventListener("beforeunload", (event) => {
  if (unsaved()) {
    event.preventDefault();
  }
});

window.addEventListener("problem", ({ detail }) => {
  if (detail === "signed_out") {
    loginPage();
  } else {
    say(detail ? errorText(detail) : lasting);
  }
});

/** Keeps a choice; the page has it at once, also when that fails. */
async function prefer(choice) {
  try {
    await post("/api/preferences", choice);
  } catch (error) {
    say(errorText(error.code));
  }
}

function choice(label, value, options, change) {
  const select = el(
    "select",
    { "aria-label": label, on: { change: () => change(select.value) } },
    ...options.map(([name, text]) => el("option", { value: name, selected: name === value }, text)),
  );
  return select;
}

function preferences() {
  const page = document.documentElement;
  const themes = ["system", "light", "dark"].map((name) => [name, t(`theme.${name}`)]);
  const languages = [
    ["en", "English"],
    ["tr", "Türkçe"],
  ];
  return el(
    "div",
    { class: "preferences" },
    choice(t("theme"), page.dataset.theme, themes, (theme) => {
      page.dataset.theme = theme;
      prefer({ theme });
    }),
    choice(t("language"), language(), languages, (name) => {
      page.lang = name;
      prefer({ language: name });
      draw();
    }),
  );
}

/**
 * Opens a session and asks for it, since a browser may not keep its cookie:
 * the error says so then.
 */
async function signIn(user, password) {
  await post("/api/login", { user, password });
  try {
    return await get("/api/session");
  } catch (error) {
    throw error.code === "signed_out" ? new Error(t("login.cookie")) : error;
  }
}

/** Keeps what was typed for the next login, but no token. */
function dropSecret() {
  const kept = unsaved();
  delete kept?.secret;
  unsaved = () => kept;
}

function loginPage() {
  view.abort();
  dropSecret();
  window.onhashchange = null;
  draw = loginPage;
  say(null);
  const user = el("input", { name: "user", autocomplete: "username", required: true });
  const password = el("input", {
    name: "password",
    type: "password",
    autocomplete: "current-password",
    required: true,
  });
  const button = el("button", { class: "button primary" }, t("login.submit"));
  const failure = el("p", { class: "failure", role: "alert", hidden: true });
  const submit = async (event) => {
    event.preventDefault();
    button.disabled = true;
    button.textContent = t("login.busy");
    failure.hidden = true;
    try {
      await enter((await signIn(user.value, password.value)).user);
    } catch (error) {
      failure.textContent = error.code ? errorText(error.code) : error.message;
      failure.hidden = false;
      password.value = "";
      password.focus();
    }
    button.disabled = false;
    button.textContent = t("login.submit");
  };
  const form = el(
    "form",
    { class: "login", on: { submit } },
    el("h1", {}, t("login.title")),
    el("label", {}, t("login.user"), user),
    el("label", {}, t("login.password"), password),
    failure,
    button,
  );
  show(app, el("main", { class: "login-page" }, notice, form, preferences()));
  user.focus();
}

async function signOut() {
  if (!(await canLeave())) {
    return;
  }
  try {
    await post("/api/logout", {});
    unsaved = () => null;
    loginPage();
  } catch (error) {
    say(errorText(error.code));
  }
}

/** Shows one job or a page of the list. */
function showJobs(main, id, query) {
  if (id) {
    jobView(main, view.signal, encodeURIComponent(id));
    return;
  }
  const page = Number(new URLSearchParams(query).get("page"));
  jobsView(main, view.signal, Number.isInteger(page) && page > 0 ? page : 1);
}

function showSection(main, section, id, query, kept) {
  if (section === "") {
    statusView(main, view.signal);
  } else if (section === "jobs") {
    showJobs(main, id, query);
  } else if (section === "settings") {
    unsaved = settingsView(main, view.signal, kept);
  } else if (section === "registrations") {
    unsaved = registrationsView(main, view.signal, kept);
  } else if (section === "system") {
    systemView(main, view.signal);
  } else {
    show(main, el("p", { class: "empty" }, t("error.not_found")));
  }
}

/**
 * Shows the view of the address in `main` and marks its menu entry. `kept` is
 * what `unsaved` gave before the page was drawn again.
 */
function route(main, links, kept) {
  view.abort();
  view = new AbortController();
  unsaved = () => null;
  lasting = null;
  say(null);
  main.replaceChildren();
  const [path, query] = location.hash.replace(/^#?\/?/, "").split("?");
  const [section, id] = path.split("/");
  for (const link of links) {
    if (link.getAttribute("href") === `#/${section}`) {
      link.setAttribute("aria-current", "page");
    } else {
      link.removeAttribute("aria-current");
    }
  }
  const own = section === unsavedSection ? kept : null;
  unsavedSection = section;
  showSection(main, section, id, query, own);
}

/**
 * Calls `follow` for each new address of the page. When the reader stays with
 * what is not saved, the address of the view comes back instead.
 */
function followAddress(follow) {
  let shown = location.hash;
  let asking = false;
  return async () => {
    // The open question is about each address that comes until its answer.
    if (asking) {
      return;
    }
    asking = true;
    const leaves = await canLeave();
    asking = false;
    if (!leaves) {
      history.replaceState(null, "", shown);
    } else if (location.hash !== shown) {
      shown = location.hash;
      follow();
    }
  };
}

/** The menu and the view for the signed in `user`. */
function frame(user) {
  view.abort();
  const main = el("main", { id: "main" });
  const links = MENU.map(([href, key]) => el("a", { href }, t(key)));
  const side = el(
    "aside",
    { class: "side", id: "side" },
    el("p", { class: "brand" }, "OpenRunner"),
    el("nav", { "aria-label": t("menu.label") }, ...links),
    el(
      "div",
      { class: "side-end" },
      preferences(),
      el("p", { class: "muted" }, user),
      el("button", { type: "button", class: "button", on: { click: signOut } }, t("logout")),
    ),
  );
  const open = (shown) => {
    side.classList.toggle("open", shown);
    toggle.setAttribute("aria-expanded", String(shown));
  };
  const toggle = el(
    "button",
    {
      type: "button",
      class: "menu-button",
      "aria-label": t("menu.open"),
      "aria-controls": "side",
      "aria-expanded": "false",
      on: { click: () => open(!side.classList.contains("open")) },
    },
    icon("menu"),
  );
  const bar = el("div", { class: "bar" }, toggle, el("span", { class: "brand" }, "OpenRunner"));
  show(app, bar, side, el("div", { class: "content" }, notice, main));
  main.addEventListener("click", () => open(false));
  const follow = followAddress(() => {
    route(main, links);
    window.scrollTo(0, 0);
  });
  window.onhashchange = () => {
    open(false);
    follow();
  };
  draw = () => frame(user);
  route(main, links, unsaved());
}

/**
 * Shows the page of the signed in `user`. The answer of GitHub goes to the
 * server first, once, and the page tells when the server refused it.
 */
async function enter(user) {
  const answer = created;
  created = null;
  frame(user);
  if (!answer) {
    return;
  }
  const refused = await give(answer);
  if (refused === "signed_out") {
    created = answer;
    loginPage();
    return;
  }
  lasting = refused && errorText(refused);
  say(lasting);
}

/**
 * Gives the `answer` of GitHub to the server. Another operation of the
 * server only delays it, because the code stays good for an hour. Resolves
 * to the code of the refusal, or to null.
 */
async function give(answer) {
  for (let left = ANSWER_TRIES; ; left -= 1) {
    try {
      await post("/api/github-app/created", answer);
      return null;
    } catch (error) {
      if (error.code !== "operation_runs" || left === 0) {
        return error.code;
      }
      lasting = t("app.waiting");
      say(lasting);
      await new Promise((resolve) => setTimeout(resolve, ANSWER_WAIT));
    }
  }
}

async function start() {
  try {
    await enter((await get("/api/session")).user);
  } catch (error) {
    if (error.code === "signed_out") {
      loginPage();
    } else {
      show(app, notice);
      say(errorText(error.code));
      setTimeout(start, 3000);
    }
  }
}

start();
