/**
 * The page that registers the GitHub App of an OpenRunner server. Its
 * address brings the manifest and the secret of the server behind the `#`.
 * The page sends them to GitHub, and GitHub sends the browser back here
 * with a code. The page shows the text that the server takes for the App.
 *
 * Everything in the address is hostile: the form goes only to GitHub, and
 * only with a manifest that leads back to this page.
 */

const REGISTER = "https://github.com/settings/apps/new";
/** Where GitHub sends the browser after it registered the App. */
const RETURN = "/connect/";
const LONGEST = 4096;
const SECRET = /^[A-Za-z0-9_-]{16,128}$/;
const CODE = /^[A-Za-z0-9_-]{1,128}$/;

/** The text of `encoded`, which is base64 for addresses without padding. */
function decoded(encoded) {
  const plain = atob(encoded.replaceAll("-", "+").replaceAll("_", "/"));
  const bytes = Uint8Array.from(plain, (letter) => letter.charCodeAt(0));
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

/** Whether `address` is this page on the site `origin`. */
function leadsBack(address, origin) {
  if (typeof address !== "string" || !URL.canParse(address)) {
    return false;
  }
  const { origin: site, pathname, search, hash } = new URL(address);
  return site === origin && pathname === RETURN && !search && !hash;
}

/** The manifest and the secret that `carried` holds, or null. */
function parts(carried) {
  const { manifest, state } = JSON.parse(carried);
  const texts = typeof manifest === "string" && typeof state === "string";
  return texts && SECRET.test(state) ? { manifest, state } : null;
}

/**
 * The form that the `hash` of the address asks for on the site `origin`:
 * where it goes, its manifest and the name of the App. Null when the hash
 * holds none that this page may send.
 */
export function formOf(hash, origin) {
  if (hash.length > LONGEST) {
    return null;
  }
  try {
    const found = parts(decoded(hash.replace(/^#/, "")));
    const { name, redirect_url: back } = JSON.parse(found?.manifest ?? "{}");
    if (!found || typeof name !== "string" || !leadsBack(back, origin)) {
      return null;
    }
    return { action: `${REGISTER}?state=${found.state}`, manifest: found.manifest, name };
  } catch {
    // A hash that is no form asks for nothing.
    return null;
  }
}

/**
 * The text for the server out of the `search` of the address that GitHub
 * sent the browser to: the code, a `.` and the secret. Null without both.
 */
export function answerOf(search) {
  const query = new URLSearchParams(search);
  const code = query.get("code") ?? "";
  const state = query.get("state") ?? "";
  return CODE.test(code) && SECRET.test(state) ? `${code}.${state}` : null;
}

/** Shows the part `id` of the page and hides the other ones. */
function show(id) {
  for (const part of document.querySelectorAll("[data-connect]")) {
    part.hidden = part.id !== id;
  }
}

/** Sends the form to GitHub, which takes a manifest only this way. */
function send({ action, manifest }) {
  const form = document.createElement("form");
  form.method = "post";
  form.action = action;
  const field = document.createElement("input");
  field.type = "hidden";
  field.name = "manifest";
  field.value = manifest;
  form.append(field);
  document.body.append(form);
  form.submit();
}

function start() {
  const answer = answerOf(location.search);
  if (location.search) {
    // The code stays out of the history of the browser.
    history.replaceState(null, "", location.pathname + location.hash);
  }
  if (answer) {
    document.getElementById("connect-text").textContent = answer;
    show("connect-answer");
    return;
  }
  const form = formOf(location.hash, location.origin);
  if (!form) {
    show("connect-none");
    return;
  }
  document.getElementById("connect-name").textContent = form.name;
  document.getElementById("connect-send").addEventListener("click", () => send(form));
  show("connect-start");
}

if (typeof document !== "undefined") {
  start();
}
