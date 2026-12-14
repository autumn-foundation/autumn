// autumn-csrf.js under `node --test`, with a stand-in for the page.
//
// `cargo test -p autumn-ui --test csrf_js` runs this file.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const SCRIPT = readFileSync(
  new URL("../../vendor/autumn-csrf.js", import.meta.url),
  "utf8",
);

// A page with one token slot whose `fetch` answers only when the test says.
function page() {
  const listeners = {};
  const input = { name: "", value: "" };
  const fetches = [];
  const document = {
    readyState: "complete",
    addEventListener(type, fn) {
      (listeners[type] ??= []).push(fn);
    },
    querySelector() {
      return input;
    },
    querySelectorAll(selector) {
      return selector.startsWith("input") ? [input] : [];
    },
  };
  const fetch = (path) =>
    new Promise((resolve) => {
      fetches.push({ path, answer: resolve });
    });
  vm.runInNewContext(SCRIPT, { document, window: document, fetch, Promise });
  const dispatch = (type, detail) => {
    const evt = {
      detail,
      defaultPrevented: false,
      preventDefault() {
        this.defaultPrevented = true;
      },
    };
    for (const fn of listeners[type] ?? []) fn(evt);
    return evt;
  };
  const answer = async (body) => {
    fetches[0].answer({ ok: true, json: async () => body });
    await tick();
  };
  return { dispatch, answer, fetches, input };
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

const TOKEN = { token: "tok", field: "_csrf", header: "X-CSRF-Token" };

for (const verb of ["get", "post"]) {
  test(`an htmx ${verb} waits for the token`, async () => {
    const p = page();
    let issued = 0;
    const evt = p.dispatch("htmx:confirm", {
      verb,
      issueRequest() {
        issued += 1;
      },
    });
    assert.equal(evt.defaultPrevented, true);
    await tick();
    assert.equal(issued, 0, "sent before the token arrived");
    assert.equal(p.fetches.length, 1);
    assert.equal(p.fetches[0].path, "/_autumn/csrf");
    await p.answer(TOKEN);
    assert.equal(issued, 1);
    assert.equal(p.input.value, "tok");
  });
}

test("an htmx get after the token goes at once", async () => {
  const p = page();
  await tick();
  await p.answer(TOKEN);
  const evt = p.dispatch("htmx:confirm", { verb: "get", issueRequest() {} });
  assert.equal(evt.defaultPrevented, false);
});

test("a failed token fetch still releases a waiting request", async () => {
  const p = page();
  let issued = 0;
  p.dispatch("htmx:confirm", { verb: "get", issueRequest() { issued += 1; } });
  await tick();
  p.fetches[0].answer({ ok: false, json: async () => null });
  await tick();
  assert.equal(issued, 1);
});
