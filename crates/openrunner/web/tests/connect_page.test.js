/**
 * The page of the documentation site that registers the GitHub App of a
 * server. Its address comes from anybody, so it is hostile input.
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import { answerOf, formOf } from "../../../../docs/assets/connect.js";

const SITE = "https://openrunner.keremgok.tr";
const STATE = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const MANIFEST = `{"name":"openrunner-example-abc123","redirect_url":"${SITE}/connect/"}`;

/** The hash of an address that carries `value` as the server writes one. */
function hashOf(value) {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return `#${Buffer.from(text).toString("base64url")}`;
}

function carrying(manifest, state = STATE) {
  const text = typeof manifest === "string" ? manifest : JSON.stringify(manifest);
  return formOf(hashOf({ manifest: text, state }), SITE);
}

// The test of the server makes the same address from the same manifest and
// secret, so the two sides agree on it.
test("the page reads the address that the server writes", () => {
  const hash =
    "#eyJtYW5pZmVzdCI6IntcIm5hbWVcIjpcIm9wZW5ydW5uZXItZXhhbXBsZS1hYmMxMjNcIixcInJlZGlyZWN0X3Vy" +
    "bFwiOlwiaHR0cHM6Ly9vcGVucnVubmVyLmtlcmVtZ29rLnRyL2Nvbm5lY3QvXCJ9Iiwic3RhdGUiOiJBQUVDQXdR" +
    "RkJnY0lDUW9MREEwT0R4QVJFaE1VRlJZWEdCa2FHeHdkSGg4In0";
  assert.deepEqual(formOf(hash, SITE), {
    // GitHub documents this address and its `state` for a manifest.
    action: `https://github.com/settings/apps/new?state=${STATE}`,
    manifest: MANIFEST,
    name: "openrunner-example-abc123",
  });
  // The same page of a site that is tried on this computer.
  const local = "http://127.0.0.1:8000";
  const tried = { name: "example", redirect_url: `${local}/connect/` };
  assert.equal(formOf(hashOf({ manifest: JSON.stringify(tried), state: STATE }), local).name, "example");
  // A name with letters of more than one byte.
  assert.equal(carrying({ name: "örnek", redirect_url: `${SITE}/connect/` }).name, "örnek");
});

// The form goes to GitHub with the session of the reader, so an address of
// somebody else must not make this site send what leads to another place.
test("an address that does not lead back to the page sends nothing", () => {
  const elsewhere = [
    "https://example.com/connect/",
    `${SITE}.example.com/connect/`,
    `${SITE}/`,
    `${SITE}/connect/?next=https://example.com/`,
    `${SITE}/connect/#x`,
    `${SITE}/connect/../other/`,
    "http://openrunner.keremgok.tr/connect/",
    "javascript:alert(1)",
    "/connect/",
    "",
    null,
    7,
  ];
  for (const address of elsewhere) {
    assert.equal(carrying({ name: "example", redirect_url: address }), null, String(address));
  }
  assert.equal(carrying({ redirect_url: `${SITE}/connect/` }), null);
  assert.equal(carrying({ name: 7, redirect_url: `${SITE}/connect/` }), null);
  // A field `action` of the address is not read.
  const asked = { action: "https://example.com/", manifest: MANIFEST, state: STATE };
  assert.equal(formOf(hashOf(asked), SITE).action, `https://github.com/settings/apps/new?state=${STATE}`);
});

test("an address without a form of the server sends nothing", () => {
  const secrets = ["", "short", `${STATE}&x=1`, `${STATE}#`, "a".repeat(129), 1234567890123456, null];
  for (const state of secrets) {
    assert.equal(carrying(MANIFEST, state), null, String(state));
  }
  const broken = ["", "#", "#%%%", "#AAAA", hashOf("no json"), hashOf("null"), hashOf("[]"), hashOf({})];
  for (const hash of broken) {
    assert.equal(formOf(hash, SITE), null, hash);
  }
  assert.equal(formOf(hashOf({ manifest: "no json", state: STATE }), SITE), null);
  assert.equal(formOf(hashOf({ manifest: { name: "example" }, state: STATE }), SITE), null);
  // Bytes that are no text.
  assert.equal(formOf(`#${Buffer.from([0xff, 0xfe]).toString("base64url")}`, SITE), null);
  const long = { name: "a".repeat(4096), redirect_url: `${SITE}/connect/` };
  assert.equal(carrying(long), null);
});

// GitHub sends the browser back with `code` and `state` in the query.
test("the text for the server is the code and the secret of the answer", () => {
  assert.equal(answerOf(`?code=0123abcd&state=${STATE}`), `0123abcd.${STATE}`);
  const none = [
    "",
    "?code=0123abcd",
    `?state=${STATE}`,
    `?code=&state=${STATE}`,
    "?code=0123abcd&state=short",
    `?code=01.23&state=${STATE}`,
    `?code=${encodeURIComponent("<b>x</b>")}&state=${STATE}`,
    `?code=${"a".repeat(129)}&state=${STATE}`,
  ];
  for (const search of none) {
    assert.equal(answerOf(search), null, search);
  }
});
