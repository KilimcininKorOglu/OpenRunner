/** The readers of the page: they take text that a job wrote. */

import assert from "node:assert/strict";
import { test } from "node:test";

import { aboutApp, aboutRead, answerOf, giveAnswer } from "../github_app.js";
import { summaryReader } from "../job.js";
import { LineReader, Outline, styled } from "../log_lines.js";
import { markdown } from "../markdown.js";
import { latest, told } from "../operation.js";
import { requestOf } from "../registrations.js";
import { changeOf, risksOf, stateFor } from "../settings.js";
import { aboutUpdate } from "../system.js";
import { TEXTS, clock, elapsed } from "../texts.js";

const TIME = "2026-01-02T03:04:05.1234567Z ";

function texts(line) {
  return line.pieces.map((piece) => piece.text).join("");
}

test("a line keeps its number over the parts of the log", () => {
  const reader = new LineReader();
  const first = reader.push(`${TIME}one\n${TIME}tw`);
  assert.deepEqual(first.map(texts), ["one"]);
  const second = reader.push("o\r\nno time\n");
  assert.deepEqual(second.map(texts), ["two", "no time"]);
  assert.deepEqual(
    second.map(({ number, time }) => [number, time]),
    [
      [2, "2026-01-02T03:04:05Z"],
      [3, null],
    ],
  );
});

test("a marker at the start gives a line its kind", () => {
  const kinds = [
    ["##[group]Run ls", "group", "Run ls"],
    ["##[endgroup]", "endgroup", ""],
    ["##[error]broken", "error", "broken"],
    ["##[warning]careful", "warning", "careful"],
    ["##[command]docker ps", "command", "docker ps"],
    ["##[unknown]x", "text", "##[unknown]x"],
    ["a ##[error]x", "text", "a ##[error]x"],
  ];
  for (const [message, kind, text] of kinds) {
    const [line] = new LineReader().push(`${TIME}${message}\n`);
    assert.equal(line.kind, kind, message);
    assert.equal(texts(line), text, message);
  }
});

const START = "##[start-action display=Say 100%25%3B[x%5D;id=comp.hello]";
const END = "##[end-action id=comp.hello;outcome=failure;conclusion=success;duration_ms=7]";

test("the lines around a step of a composite action are read", () => {
  const [start, end] = new LineReader().push(`${TIME}${START}\n${TIME}${END}\n`);
  assert.deepEqual([start.kind, start.id, texts(start)], ["start", "comp.hello", "Say 100%;[x]"]);
  assert.deepEqual(
    [end.kind, end.id, end.conclusion, end.milliseconds],
    ["end", "comp.hello", "success", 7],
  );
  // A name that was escaped twice is only read once.
  const [twice] = new LineReader().push(`${TIME}##[start-action display=%253B;id=a]\n`);
  assert.equal(texts(twice), "%3B");
});

// A job can write such a line only inside a message, and then without a time.
test("a line that is not whole or has no time is a text", () => {
  for (const line of [
    START,
    END,
    `${TIME}##[\\start-action display=x;id=a]`,
    `${TIME}##[start-action display=x]`,
    `${TIME}##[start-action display=x;id=a`,
    `${TIME}##[start-action id=a]`,
    `${TIME}##[end-action id=a;outcome=success;conclusion=success]`,
    `${TIME}##[end-action id=a;outcome=success;conclusion=__proto__;duration_ms=1]`,
    `${TIME}##[end-action id=a;outcome=success;conclusion=success;duration_ms=x]`,
    `${TIME}a ##[start-action display=x;id=a]`,
  ]) {
    const [read] = new LineReader().push(`${line}\n`);
    assert.equal(read.kind, "text", line);
    assert.equal(texts(read), line.replace(TIME, ""));
  }
});

test("a part of a log holds the parts inside it", () => {
  const place = (lines) => {
    const outline = new Outline();
    return lines.map((line) => {
      const { ends, begins } = outline.place(line);
      return begins ? `${ends}+` : ends;
    });
  };
  const start = (id) => ({ kind: "start", id });
  const end = (id) => ({ kind: "end", id });
  const [group, endgroup, text] = ["group", "endgroup", "text"].map((kind) => ({ kind }));
  assert.deepEqual(
    place([start("a"), group, text, endgroup, start("a.b"), end("a.b"), end("a"), text]),
    ["0+", "0+", 0, 1, "0+", 1, 1, 0],
  );
  // A group that was left open ends with the next group or step.
  assert.deepEqual(place([group, group, start("a"), group, end("a")]), ["0+", "1+", "1+", "0+", 2]);
  // An end without a start ends nothing, and one ends what is inside it.
  assert.deepEqual(place([end("a"), endgroup, start("a"), end("b")]), [0, 0, "0+", 0]);
  assert.deepEqual(place([start("a"), start("a.b"), end("a"), end("a.b")]), ["0+", "0+", 2, 0]);
  const deep = place(Array(1000).fill(start("a")));
  assert.ok(deep.filter((step) => step === "0+").length < 100);
});

test("a short time has milliseconds", () => {
  globalThis.document = { documentElement: { lang: "en" } };
  try {
    assert.deepEqual([0, 7, 999, 1000, 61000].map(elapsed), ["0ms", "7ms", "999ms", "1s", "1m 1s"]);
  } finally {
    delete globalThis.document;
  }
});

test("style codes color the text after them until a reset", () => {
  assert.deepEqual(styled("a\x1b[1;31mb\x1b[0mc"), [
    { text: "a", style: {} },
    { text: "b", style: { bold: true, fg: 1 } },
    { text: "c", style: {} },
  ]);
  const color = (codes) => styled(`\x1b[${codes}mx`)[0].style;
  assert.deepEqual(color("94"), { fg: 12 });
  assert.deepEqual(color("38;5;9"), { fg: 9 });
  // The color cube: 16 + 36 r + 6 g + b with the levels 0, 95, 135, ...
  assert.deepEqual(color("38;5;196"), { fg: "rgb(255, 0, 0)" });
  assert.deepEqual(color("48;5;232"), { bg: "rgb(8, 8, 8)" });
  assert.deepEqual(color("38;2;1;2;3"), { fg: "rgb(1, 2, 3)" });
  assert.deepEqual(color("38;2;1;2;3;1"), { fg: "rgb(1, 2, 3)", bold: true });
});

test("a wrong color is none and another escape sequence is not shown", () => {
  for (const codes of ["38;5;256", "38;5", "38;2;1;2", "38;2;1;2;999", "38"]) {
    const [piece] = styled(`\x1b[${codes}mx`);
    assert.equal(piece.style.fg ?? null, null, codes);
    assert.equal(piece.text, "x", codes);
  }
  const hidden = "\x1b[2K\x1b[1Ga\x1b]8;;https://example.com\x07b\x1b]0;title\x1b\\c";
  assert.equal(styled(hidden).map((piece) => piece.text).join(""), "abc");
});

test("the marks of a summary become elements", () => {
  assert.deepEqual(markdown("# A `b` #\n\nx **y** *z* ~~w~~"), [
    ["h1", {}, "A ", ["code", {}, "b"]],
    ["p", {}, "x ", ["strong", {}, "y"], " ", ["em", {}, "z"], " ", ["del", {}, "w"]],
  ]);
  assert.deepEqual(markdown("| a | b |\n|---|--:|\n| 1 | x \\| y |"), [
    [
      "div",
      { class: "table" },
      [
        "table",
        {},
        ["thead", {}, ["tr", {}, ["th", {}, "a"], ["th", { class: "right" }, "b"]]],
        ["tbody", {}, ["tr", {}, ["td", {}, "1"], ["td", { class: "right" }, "x | y"]]],
      ],
    ],
  ]);
  assert.deepEqual(markdown("- a\n  - b\n- [x] c\n\n1. d"), [
    ["ul", {}, ["li", {}, "a", ["ul", {}, ["li", {}, "b"]]], ["li", {}, "☑ c"]],
    ["ol", {}, ["li", {}, "d"]],
  ]);
  assert.deepEqual(markdown("```sh\n# no *mark*\n```\n> q"), [
    ["pre", {}, ["code", {}, "# no *mark*"]],
    ["blockquote", {}, ["p", {}, "q"]],
  ]);
  assert.deepEqual(markdown("snake_case_name and 2 * 3 * 4"), [
    ["p", {}, "snake_case_name and 2 * 3 * 4"],
  ]);
});

/** Every tag and every address in a tree. */
function parts(tree, found = { tags: new Set(), addresses: [] }) {
  if (typeof tree !== "string") {
    const [tag, attributes, ...children] = tree;
    found.tags.add(tag);
    if (attributes.href) {
      found.addresses.push(attributes.href);
    }
    children.forEach((child) => parts(child, found));
  }
  return found;
}

test("a summary is read in parts and goes on where it ended", async (context) => {
  let stored = "one\n";
  const asked = [];
  // Gives three characters at a time.
  context.mock.method(globalThis, "fetch", async (path) => {
    asked.push(path);
    const offset = Number(new URL(path, "http://localhost").searchParams.get("offset"));
    const text = stored.slice(offset, offset + 3);
    const body = { text, next: offset + text.length, more: text.length === 3 };
    return { ok: true, json: async () => body };
  });
  const read = summaryReader("/summary", new AbortController().signal);
  assert.equal(await read(), "one\n");
  stored += "\ntwo\n";
  asked.length = 0;
  assert.equal(await read(), "one\n\ntwo\n");
  assert.equal(asked[0], "/summary?offset=4");
});

test("a summary makes no element of its own and only web links", () => {
  const hostile = [
    "<script>alert(1)</script>",
    '<img src=x onerror="alert(1)">',
    "[a](javascript:alert(1))",
    "[a](JaVaScRiPt:alert(1))",
    "[a](data:text/html,x)",
    "[a](//example.com)",
    "[a](/api/logout)",
    "![a](https://example.com/pixel.png)",
    "![a](javascript:alert(1))",
    "`<b>`",
  ];
  const known = ["p", "code"];
  for (const text of hostile) {
    for (const node of markdown(text)) {
      const { tags, addresses } = parts(node);
      assert.deepEqual([...tags].filter((tag) => !known.includes(tag)), [], text);
      assert.deepEqual(addresses, [], text);
    }
  }
  const [linked] = markdown("[site](https://example.com/a) https://example.com/b");
  assert.deepEqual(parts(linked).addresses, ["https://example.com/a", "https://example.com/b"]);
  assert.deepEqual(linked[2][1], {
    href: "https://example.com/a",
    target: "_blank",
    rel: "noopener noreferrer",
  });
});

test("no text keeps the readers busy", () => {
  const size = 1024 * 1024;
  const units = [
    "*", "_", "`", "[", "![", "[![", "**a", "__a ", "~~", "|", "|-", "> ", "- ", "  - a\n",
    "#", "# ", "(", "\\", "https://", "[a](https://a ", "\n", " \n", "1. ", "a\n", "|a|\n|-|\n",
    "```\n", "> - ", "- a\n\n", "*a ", "_a_b", " ", "\t", "<", "- - ", "--- ", "[ ] ",
  ];
  const isQuick = (name, read) => {
    // The time of this process only; other programs also use the processor.
    const started = process.cpuUsage();
    read();
    const took = process.cpuUsage(started).user / 1000;
    assert.ok(took < 10000, `${JSON.stringify(name)} took ${Math.round(took)} ms`);
  };
  for (const unit of units) {
    isQuick(unit, () => markdown(unit.repeat(size / unit.length)));
  }
  for (const unit of ["\x1b", "\x1b[", "\x1b]", "\x1b[1;", "\x1b[31m", "##[", "1"]) {
    isQuick(unit, () => new LineReader().push(`${unit.repeat(size / unit.length)}\n`));
  }
  for (const unit of [";", "%", "%25", "=", "]", "id=", "##[start-action "]) {
    const line = `${TIME}##[start-action display=${unit.repeat(size / unit.length)};id=a]\n`;
    isQuick(`name of ${unit}`, () => new LineReader().push(line));
  }
  // Long lines that are nearly a mark: a pattern that tries each way to
  // split the repeated part takes the square of its length.
  for (const start of ["", "# ", "|", "- ", "> ", "-", "[a](", "**"]) {
    for (const unit of [" ", "#", "-", "- ", "|", "|-", "*", "_", "`", "[", "\\", ":"]) {
      for (const end of ["x", "-x", "|x"]) {
        const line = `${start}${unit.repeat(9900 / unit.length)}${end}\n`;
        isQuick(`${start}, ${unit}, ${end}`, () => markdown(line.repeat(size / line.length)));
      }
    }
  }
});

test("a small text makes no huge table", () => {
  const columns = 400;
  const text = `${"|a".repeat(columns)}|\n${"|-".repeat(columns)}|\n${"|b|\n".repeat(2000)}`;
  const size = (tree) =>
    typeof tree === "string" ? 1 : tree.slice(2).reduce((sum, child) => sum + size(child), 1);
  const [table] = markdown(text);
  assert.equal(table[1].class, "table");
  assert.ok(size(table) < text.length, `${size(table)} nodes of ${text.length} characters`);
});

test("the time of a line is the one of the reader", () => {
  const zone = process.env.TZ;
  process.env.TZ = "Asia/Kolkata";
  try {
    // UTC and 5 hours 30 minutes.
    assert.equal(clock("2026-01-02T03:04:05Z"), "08:34:05");
    assert.equal(clock("2026-99-99T99:99:99Z"), "2026-99-99T99:99:99Z");
  } finally {
    if (zone === undefined) {
      delete process.env.TZ;
    } else {
      process.env.TZ = zone;
    }
  }
});

/** The settings as the server shows them. */
const VIEW = {
  revision: "r1",
  settings: [
    { key: "label", kind: "text", value: "openrunner", locked: false },
    { key: "cache_max_size", kind: "size", value: "10GB", locked: false },
    { key: "history_max_days", kind: "days", value: 90, locked: false },
    { key: "max_concurrent_jobs", kind: "count", value: 0, locked: false },
    { key: "fork_pull_requests_disabled", kind: "names", value: ["b", "a"], locked: false },
    { key: "log_level", kind: { choice: ["info", "debug"] }, value: "info", locked: true },
    { key: "auto_update", kind: "switch", value: false, locked: false },
  ],
  registrations: [
    {
      name: "a",
      execution_mode: "host",
      cpus: "2",
      memory: null,
      cache_server: "false",
      extra_env: "A=1\nB=2",
    },
    {
      name: "__proto__",
      execution_mode: null,
      cpus: null,
      memory: null,
      cache_server: null,
      extra_env: null,
    },
  ],
  registrations_locked: ["execution_mode"],
};

/** What the controls hold: the values of `VIEW` with these changes. */
function held(settings = {}, registrations = {}) {
  const own = (name, values) => [name, new Map(Object.entries({ ...values, ...registrations[name] }))];
  return {
    settings: new Map(
      Object.entries({
        label: "openrunner",
        cache_max_size: "10GB",
        history_max_days: "90",
        max_concurrent_jobs: "0",
        fork_pull_requests_disabled: ["a", "b"],
        log_level: "info",
        auto_update: false,
        ...settings,
      }),
    ),
    registrations: new Map([
      own("a", {
        execution_mode: "host",
        cpus: "2",
        memory: "",
        cache_server: "false",
        extra_env: "A=1\nB=2",
      }),
      own("__proto__", { execution_mode: "", cpus: "", memory: "", cache_server: "", extra_env: "" }),
    ]),
  };
}

// The server keeps what a change does not name, refuses one that names a
// locked value, and takes days as a number and null to remove a value.
test("only what the reader changed goes to the server", () => {
  const sent = (...changes) => JSON.stringify(changeOf(VIEW, held(...changes)));
  assert.equal(sent(), '{"revision":"r1","settings":{},"registrations":{}}');
  assert.equal(
    sent({ label: "team", history_max_days: "30", fork_pull_requests_disabled: [] }),
    '{"revision":"r1","settings":{"label":"team","history_max_days":30,"fork_pull_requests_disabled":[]},"registrations":{}}',
  );
  assert.equal(
    sent({ max_concurrent_jobs: "2" }),
    '{"revision":"r1","settings":{"max_concurrent_jobs":2},"registrations":{}}',
  );
  assert.equal(
    sent({ auto_update: true }),
    '{"revision":"r1","settings":{"auto_update":true},"registrations":{}}',
  );
  assert.equal(
    sent({ history_max_days: "", log_level: "debug" }),
    '{"revision":"r1","settings":{"history_max_days":null},"registrations":{}}',
  );
  assert.equal(
    sent({}, { a: { cpus: "", memory: "4GB", execution_mode: "auto" } }),
    '{"revision":"r1","settings":{},"registrations":{"a":{"cpus":null,"memory":"4GB"}}}',
  );
  assert.equal(
    sent({}, { a: { cache_server: "" } }),
    '{"revision":"r1","settings":{},"registrations":{"a":{"cache_server":null}}}',
  );
  assert.equal(
    sent({}, { a: { extra_env: "A=1\nB=3" } }),
    '{"revision":"r1","settings":{},"registrations":{"a":{"extra_env":"A=1\\nB=3"}}}',
  );
  assert.equal(
    sent({}, { a: { extra_env: "" } }),
    '{"revision":"r1","settings":{},"registrations":{"a":{"extra_env":null}}}',
  );
  assert.equal(
    sent({}, JSON.parse('{"__proto__":{"cpus":"1"}}')),
    '{"revision":"r1","settings":{},"registrations":{"__proto__":{"cpus":"1"}}}',
  );
});

// The server refuses a change that names the revision of an older file.
test("what was typed before another change of the file is not saved over it", () => {
  const kept = { view: VIEW, values: held({ label: "team" }) };
  const revisionSent = (view) => changeOf(stateFor(view, kept), kept.values).revision;
  assert.equal(revisionSent({ ...VIEW, revision: "r2" }), "r1");
  const restarted = { ...VIEW, needs_restart: [] };
  assert.equal(stateFor(restarted, kept), restarted);
  assert.equal(stateFor(restarted, null), restarted);
});

test("a change that can close the page to the reader is asked for", () => {
  assert.deepEqual(risksOf({ settings: { label: "x", web_listen: "127.0.0.1:8091" } }), []);
  assert.deepEqual(risksOf({ settings: { web_listen: "" } }), ["settings.ask.web_listen"]);
  assert.deepEqual(risksOf({ settings: { web_url: "" } }), ["settings.ask.web_url"]);
});

// These are refusals: the server had no error of its own.
test("each refused change has a text of its own", () => {
  for (const code of [
    "app_connected",
    "bad_request",
    "broken_file",
    "cannot_install",
    "cannot_serve",
    "cannot_start",
    "file_changed",
    "invalid_setting",
    "locked",
    "long_label",
    "no_new_version",
    "no_restart",
    "one_token",
    "operation_runs",
    "read_only",
    "restarting",
    "too_large",
    "unknown_registration",
    "wrong_state",
  ]) {
    assert.ok(`error.${code}` in TEXTS.en, code);
  }
});

// The server refuses a request with two tokens, and an unknown name in it.
test("a new registration is sent with one token and without what is empty", () => {
  const values = [
    ["url", "https://github.com/example-owner/example-repo"],
    ["kind", "token"],
    ["token", "t"],
    ["name", ""],
    ["labels", "gpu,large"],
    ["replace", false],
    ["ephemeral", true],
  ];
  const url = values[0][1];
  assert.deepEqual(requestOf(new Map(values)), { url, token: "t", labels: "gpu,large", ephemeral: true });
  const pat = requestOf(new Map([...values, ["kind", "pat"]]));
  assert.deepEqual([pat.pat, "token" in pat, "kind" in pat], ["t", false, false]);
  assert.deepEqual(requestOf(new Map()), {});
});

/** What the reader is told in English about an operation of the server. */
function toldInEnglish(more) {
  const operation = { id: 1, kind: "add", name: "a", state: "failed", code: null, on_github: null };
  globalThis.document = { documentElement: { lang: "en" } };
  try {
    return told({ ...operation, ...more });
  } finally {
    delete globalThis.document;
  }
}

test("the reader is told how each operation goes and why it failed", () => {
  for (const code of [
    "app_connected",
    "bad_release",
    "broken_registration",
    "code_refused",
    "files_left",
    "github_failed",
    "github_unreachable",
    "internal",
    "leftover",
    "name_taken",
    "no_group",
    "no_labels",
    "not_installed",
    "not_saved",
    "not_trusted",
    "release_unreachable",
    "settings_kept",
    "taken_on_github",
    "token_refused",
    "wrong_name",
    "wrong_url",
  ]) {
    const text = TEXTS.en[`operation.code.${code}`];
    assert.ok(text && toldInEnglish({ code }).endsWith(text), code);
  }
  for (const state of ["running", "done", "failed"]) {
    assert.ok(toldInEnglish({ kind: "connect", state }).startsWith(TEXTS.en[`operation.connect.${state}`]));
  }
  for (const kind of ["add", "remove", "update"]) {
    for (const state of ["running", "done", "failed"]) {
      const text = TEXTS.en[`operation.${kind}.${state}`].replace("{name}", "a");
      assert.equal(toldInEnglish({ kind, state }), text);
    }
  }
});

// Only the reader can remove what GitHub alone has, and no token helps to
// remove what GitHub does not have any more.
test("the reader is told what only they can do", () => {
  // GitHub registers an App before the server gets its key.
  const connect = (state, code) => toldInEnglish({ kind: "connect", state, code });
  for (const code of ["code_refused", "github_unreachable", "internal"]) {
    assert.ok(connect("failed", code).endsWith(TEXTS.en["app.left"]), code);
  }
  for (const state of ["running", "done"]) {
    assert.ok(!connect(state, null).includes(TEXTS.en["app.left"]), state);
  }
  assert.ok(!toldInEnglish({ kind: "add" }).includes(TEXTS.en["app.left"]));
  const left = toldInEnglish({ code: "not_saved", on_github: { name: "runner-1", id: 36 } });
  assert.match(left, /runner-1.*36/);
  const refused = (kind) => toldInEnglish({ kind, code: "token_refused" });
  assert.ok(refused("remove").endsWith(TEXTS.en["operation.only_files"]));
  assert.ok(!refused("add").includes(TEXTS.en["operation.only_files"]));
});

// The page asks again and again, and an answer may be on its way while the
// reader starts something.
test("an answer from before the start of an operation is left out", () => {
  const [first, second] = [{ id: 1, state: "done" }, { id: 2, state: "running" }];
  assert.equal(latest(second, first), second);
  assert.equal(latest(second, null), second);
  assert.equal(latest(first, second), second);
  const ended = { id: 2, state: "done" };
  assert.equal(latest(second, ended), ended);
  assert.equal(latest(null, null), null);
});

// GitHub sends the browser back with `?code=…&state=…`; anybody can open the
// page with another query.
test("only a whole answer of GitHub is taken from the address", () => {
  assert.deepEqual(answerOf("?code=abc&state=s-_1"), { code: "abc", state: "s-_1" });
  assert.deepEqual(answerOf("?state=s&x=1&code=a%20b"), { code: "a b", state: "s" });
  for (const other of ["", "?", "?code=abc", "?state=s", "?code=&state=s", "?code=abc&state=", "?page=2"]) {
    assert.equal(answerOf(other), null, other);
  }
});

// GitHub takes the code for an hour, so a server that carries out another
// operation gets the answer again. Another refusal is final.
test("the answer of GitHub waits only for a server that is busy", async () => {
  const answer = { code: "abc", state: "s" };
  const refusal = (code) => Object.assign(new Error(code), { code });
  const given = async (results, tries) => {
    const seen = { posts: [], waits: 0, told: 0 };
    const send = async (path, body) => {
      seen.posts.push([path, body]);
      const result = results[Math.min(seen.posts.length, results.length) - 1];
      if (result) {
        throw refusal(result);
      }
    };
    const wait = async () => {
      seen.waits += 1;
    };
    const waiting = () => {
      seen.told += 1;
    };
    const refused = await giveAnswer(answer, { wait, waiting, tries, send });
    return [refused, seen.posts.length, seen.waits, seen.told];
  };

  assert.deepEqual(await given(["operation_runs", "operation_runs", null], 5), [null, 3, 2, 2]);
  assert.deepEqual(await given(["wrong_state"], 5), ["wrong_state", 1, 0, 0]);
  assert.deepEqual(await given(["operation_runs", "signed_out"], 5), ["signed_out", 2, 1, 1]);
  // A server that stays busy is asked once and then `tries` times more.
  assert.deepEqual(await given(["operation_runs"], 2), ["operation_runs", 3, 2, 2]);
  const posts = [];
  const send = async (...call) => posts.push(call);
  await giveAnswer(answer, { wait: null, waiting: null, tries: 0, send });
  assert.deepEqual(posts, [["/api/github-app/created", answer]]);
});

test("a new GitHub App is offered only to a server without one", () => {
  const install = "https://github.com/apps/example-app/installations/new";
  const connected = { state: "connected", slug: "example-app", owner: "example-owner", install };
  assert.deepEqual(aboutApp(connected, null), {
    about: "app.connected",
    values: { slug: "example-app", owner: "example-owner" },
    install,
    canConnect: false,
  });
  const none = aboutApp({ state: "none" }, null);
  assert.deepEqual([none.about, none.install, none.canConnect], ["app.none", null, true]);
  assert.equal(aboutApp({ state: "none" }, { state: "running" }).canConnect, false);
  assert.equal(aboutApp({ state: "none" }, { state: "failed" }).canConnect, true);
  const broken = aboutApp({ state: "broken", reason: "why" }, null);
  assert.deepEqual([broken.about, broken.values.reason, broken.canConnect], ["app.broken", "why", false]);
});

test("the last read of the repositories of the App is told, also when it failed", () => {
  const app = { state: "connected", slug: "example-app", owner: "example-owner", install: "" };
  assert.equal(aboutRead(app), null);
  assert.equal(aboutRead({ state: "none" }), null);
  // A status of another state must not be read as a read of the App.
  assert.equal(aboutRead({ state: "broken", reason: "why", read: { at: "t", repositories: 1 } }), null);
  const at = "2026-01-02T03:04:05.000Z";
  assert.deepEqual(aboutRead({ ...app, read: { at, repositories: 0, failure: null } }), {
    about: "app.read",
    values: { at, count: 0 },
  });
  assert.deepEqual(aboutRead({ ...app, read: { at, repositories: null, failure: "<b>401</b>" } }), {
    about: "app.read_failed",
    values: { at, reason: "<b>401</b>" },
  });
  for (const language of ["en", "tr"]) {
    for (const key of ["app.read", "app.read_failed", "settings.about.github_app_sync"]) {
      assert.ok(TEXTS[language][key], `${language} ${key}`);
    }
  }
});

test("a new version is offered only where the service can install it", () => {
  const found = { new_version: "2.0.0", can_update: true };
  assert.equal(aboutUpdate({ new_version: null, can_update: true }, null), "update.none");
  assert.equal(aboutUpdate(found, null), "update.about");
  assert.equal(aboutUpdate({ ...found, can_update: false }, null), "update.impossible");
  assert.equal(aboutUpdate(found, { state: "failed" }), "update.about");
  assert.equal(aboutUpdate(found, { state: "running" }), null);
  assert.equal(aboutUpdate({ ...found, new_version: null }, { state: "done" }), null);
});

test("each text is there in both languages with the same values", () => {
  const values = (text) => (text.match(/\{\w+\}/g) ?? []).sort();
  assert.deepEqual(Object.keys(TEXTS.tr).sort(), Object.keys(TEXTS.en).sort());
  for (const [key, text] of Object.entries(TEXTS.en)) {
    assert.deepEqual(values(TEXTS.tr[key]), values(text), key);
  }
});
