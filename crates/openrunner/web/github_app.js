/** The GitHub App of the server: which one it has and how it gets one. */

import { post, report } from "./api.js";
import { el } from "./dom.js";
import { isRunning } from "./operation.js";
import { dateTime, errorText, t } from "./texts.js";

/**
 * What GitHub sent the browser back with in the query `search` of the
 * address, or null when it is not the whole answer.
 */
export function answerOf(search) {
  const values = new URLSearchParams(search);
  const [code, state] = [values.get("code"), values.get("state")];
  return code && state ? { code, state } : null;
}

/**
 * What the reader is told about the App `app` of the status: the text and its
 * values, the address that chooses the repositories, and whether a new App
 * can be connected while `operation` is the last one.
 */
export function aboutApp(app, operation) {
  if (app.state === "connected") {
    const { slug, owner, install } = app;
    return { about: "app.connected", values: { slug, owner }, install, canConnect: false };
  }
  if (app.state === "broken") {
    return { about: "app.broken", values: { reason: app.reason }, install: null, canConnect: false };
  }
  return { about: "app.none", values: {}, install: null, canConnect: !isRunning(operation) };
}

/**
 * What the reader is told about the last time the server read the
 * repositories of the App `app`: the text and its values, with the time as
 * the server gave it. Null while there was no read.
 */
export function aboutRead(app) {
  const read = app.state === "connected" ? app.read : null;
  if (!read) {
    return null;
  }
  if (read.failure) {
    return { about: "app.read_failed", values: { at: read.at, reason: read.failure } };
  }
  return { about: "app.read", values: { at: read.at, count: read.repositories } };
}

/**
 * Gives the server the `answer` of GitHub. A server that carries out another
 * operation only delays it, because the code stays good for an hour: the
 * answer is given again after `wait()`, `tries` times at most, and
 * `waiting()` tells the reader each time. Resolves to the code of the
 * refusal, or to null.
 */
export async function giveAnswer(answer, { wait, waiting, tries, send = post }) {
  for (let left = tries; ; left -= 1) {
    try {
      await send("/api/github-app/created", answer);
      return null;
    } catch (error) {
      if (error.code !== "operation_runs" || left === 0) {
        return error.code;
      }
      waiting();
      await wait();
    }
  }
}

/** Leaves the page for GitHub with the form that registers the App. */
function send({ action, manifest }) {
  const field = el("input", { type: "hidden", name: "manifest", value: manifest });
  const form = el("form", { method: "post", action, hidden: true }, field);
  document.body.append(form);
  form.submit();
}

/** The part of the page about the App; `update` shows a new status. */
export function appView() {
  const about = el("p", {});
  const read = el("p", { hidden: true });
  const failure = el("p", { class: "failure", role: "alert", hidden: true });
  const connect = async () => {
    failure.hidden = true;
    button.disabled = true;
    try {
      send(await post("/api/github-app/connect", {}));
    } catch (error) {
      button.disabled = false;
      if (error.code === "signed_out") {
        report(error);
        return;
      }
      failure.textContent = errorText(error.code);
      failure.hidden = false;
    }
  };
  const button = el(
    "button",
    { type: "button", class: "button primary", on: { click: connect } },
    t("app.connect"),
  );
  const link = el("a", { class: "button", rel: "noreferrer" }, t("app.install"));
  const element = el(
    "section",
    { class: "action" },
    el("h2", {}, t("app.title")),
    about,
    read,
    button,
    link,
    failure,
  );
  const update = (app, operation) => {
    const told = aboutApp(app, operation);
    about.textContent = t(told.about, told.values);
    const last = aboutRead(app);
    read.hidden = !last;
    if (last) {
      read.textContent = t(last.about, { ...last.values, at: dateTime(last.values.at) });
    }
    button.hidden = app.state !== "none";
    button.disabled = !told.canConnect;
    link.hidden = !told.install;
    if (told.install) {
      link.href = told.install;
    }
  };
  return { element, update };
}
