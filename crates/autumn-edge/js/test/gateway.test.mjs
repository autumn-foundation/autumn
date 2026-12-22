// The JS gateway's contract, under `node --test`.
//
// The capsules here are assembled byte by byte (see `respond`), so this file
// needs no wasm toolchain. `cargo test -p autumn-edge --features host --test
// js_host` runs it; so does `node --test crates/autumn-edge/js/test/`.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { test } from "node:test";
import { gzipSync } from "node:zlib";

import {
  Capsule,
  checkResponseHeader,
  createEdgeGateway,
  decodeBase64,
  intoResponse,
  isSafePath,
  requestFrame,
} from "../autumn-edge-host.mjs";

import { respond } from "./capsules.mjs";

const b64 = (text) => btoa(text);
const served = (status, headers = [], body = "") =>
  JSON.stringify({ op: "response", status, headers, body_b64: b64(body) }) + "\n";
const declined = (reason) =>
  JSON.stringify({ op: "fallthrough", reason, detail: "the edge says no" }) + "\n";

/// An in-process origin that records what reached it.
function recordingOrigin() {
  const seen = [];
  const origin = async (request) => {
    seen.push({
      method: request.method,
      url: request.url,
      headers: Object.fromEntries(request.headers),
      body: request.body ? await request.text() : "",
    });
    return new Response("origin answer", {
      status: 201,
      headers: { "x-origin": "yes", "set-cookie": "sid=1" },
    });
  };
  return { origin, seen };
}

// ── the edge lane ────────────────────────────────────────────────────

test("the assembler builds a capsule the host can run", () => {
  const capsule = new Capsule(respond([served(200)]));
  assert.deepEqual(capsule.imports(), ["wasi_snapshot_preview1::fd_write"]);
  const outcome = capsule.runSync({ method: "GET", uri: "/", headers: [] });
  assert.equal(outcome.kind, "served");
});

test("an edge answer is served and the origin is not asked", async () => {
  const { origin, seen } = recordingOrigin();
  const gateway = createEdgeGateway({
    capsule: respond([served(200, [["content-type", "text/plain"]], "edge answer")]),
    origin,
  });
  const { response, lane } = await gateway.handle(new Request("https://edge.test/greet/ada"));
  assert.equal(lane, "edge");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "text/plain");
  assert.equal(await response.text(), "edge answer");
  assert.equal(seen.length, 0);
});

test("a HEAD answer has no body", async () => {
  const gateway = createEdgeGateway({
    capsule: respond([served(200, [["content-length", "11"]])]),
    origin: () => assert.fail("the origin is not asked"),
  });
  const { response, lane } = await gateway.handle(
    new Request("https://edge.test/x", { method: "HEAD" }),
  );
  assert.equal(lane, "edge");
  assert.equal(await response.text(), "");
});

test("responseHeaders replace the capsule's and are validated up front", async () => {
  const gateway = createEdgeGateway({
    capsule: respond([served(200, [["x-frame-options", "SAMEORIGIN"]], "x")]),
    origin: () => assert.fail("the origin is not asked"),
    responseHeaders: [
      ["X-Frame-Options", "DENY"],
      ["access-control-allow-origin", "*"],
    ],
  });
  const response = await gateway.fetch(new Request("https://edge.test/x"));
  assert.equal(response.headers.get("x-frame-options"), "DENY");
  assert.equal(response.headers.get("access-control-allow-origin"), "*");
  for (const bad of ["set-cookie", "Content-Length", "x-autumn-edge-fallthrough", "connection"]) {
    assert.throws(() => checkResponseHeader(bad));
    assert.throws(() =>
      createEdgeGateway({ capsule: respond([]), origin: "https://o.test", responseHeaders: [[bad, "1"]] }),
    );
  }
});

// ── what the gateway refuses from a capsule ──────────────────────────

test("an unsafe capsule answer becomes a capsule_error fallthrough", async () => {
  const unsafe = [
    served(200, [["set-cookie", "sid=1"]], "x"),
    served(200, [["x-autumn-edge-fallthrough", "unknown_route"]]),
    served(200, [["transfer-encoding", "chunked"]]),
    served(199),
    served(600),
    served(204, [], "body"),
    served(304, [], "body"),
    served(200, [["content-length", "3"]], "x"),
    served(200, [["content-length", "1"], ["content-length", "2"]], "x"),
    served(204, [["content-length", "0"]]),
    served(205, [["content-length", "1"]]),
    served(200, [["x-bad", "line\u0001"]], "x"),
    served(200, [["bad name", "x"]], "x"),
  ];
  for (const line of unsafe) {
    const { origin, seen } = recordingOrigin();
    const gateway = createEdgeGateway({ capsule: respond([line]), origin });
    const { response, lane, reason } = await gateway.handle(new Request("https://edge.test/x"));
    assert.equal(lane, "fallthrough", line);
    assert.equal(reason, "capsule_error", line);
    assert.equal(response.status, 201, line);
    assert.equal(seen.length, 1, line);
  }
});

test("intoResponse keeps the content-length rules of RFC 9110 8.6", () => {
  const response = (status, headers, body = "") => ({
    status,
    headers,
    body: new TextEncoder().encode(body),
  });
  assert.ok(intoResponse(response(200, [["content-length", "2"]], "hi"), false));
  assert.ok(intoResponse(response(304, [["content-length", "99"]]), false));
  assert.ok(intoResponse(response(205, [["content-length", "0"]]), false));
  assert.ok(intoResponse(response(200, [["content-length", "99"]]), true));
  assert.equal(intoResponse(response(200, [["content-length", "-1"]], ""), false), null);
});

// ── fallthrough ──────────────────────────────────────────────────────

test("every decline forwards the original request to the origin", async () => {
  for (const reason of ["unknown_route", "missing_capability", "capsule_error"]) {
    const { origin, seen } = recordingOrigin();
    const gateway = createEdgeGateway({ capsule: respond([declined(reason)]), origin });
    const { response, lane, reason: why } = await gateway.handle(
      new Request("https://edge.test/p?q=1", {
        headers: {
          cookie: "sid=secret",
          authorization: "Bearer t",
          "cf-access-jwt-assertion": "ey.cf",
          accept: "text/html",
        },
      }),
    );
    assert.equal(lane, "fallthrough");
    assert.equal(why, reason);
    assert.equal(response.status, 201);
    assert.equal(response.headers.get("set-cookie"), "sid=1");
    assert.equal(await response.text(), "origin answer");
    // The origin gets the credentials the capsule never saw.
    assert.equal(seen[0].headers.cookie, "sid=secret");
    assert.equal(seen[0].headers.authorization, "Bearer t");
    assert.equal(seen[0].headers["cf-access-jwt-assertion"], "ey.cf");
    assert.equal(seen[0].url, "https://edge.test/p?q=1");
  }
});

test("a trap and a silent capsule fall through", async () => {
  for (const capsule of [respond([], { trap: true }), respond([])]) {
    const { origin } = recordingOrigin();
    const gateway = createEdgeGateway({ capsule, origin });
    const { lane, reason } = await gateway.handle(new Request("https://edge.test/x"));
    assert.equal(lane, "fallthrough");
    assert.equal(reason, "capsule_error");
  }
});

test("a write goes to the origin with its body, and the capsule is not run", async () => {
  const { origin, seen } = recordingOrigin();
  const gateway = createEdgeGateway({ capsule: respond([], { trap: true }), origin });
  const { lane, reason } = await gateway.handle(
    new Request("https://edge.test/feedback", { method: "POST", body: "hello" }),
  );
  assert.equal(lane, "fallthrough");
  assert.equal(reason, "method_not_edge_eligible");
  assert.equal(seen[0].method, "POST");
  assert.equal(seen[0].body, "hello");
});

test("an upgrade handshake goes to the origin, with its pair kept", async () => {
  const { origin, seen } = recordingOrigin();
  const gateway = createEdgeGateway({ capsule: respond([served(200)]), origin });
  const { lane } = await gateway.handle(
    new Request("https://edge.test/ws", {
      headers: { connection: "keep-alive, Upgrade", upgrade: "websocket" },
    }),
  );
  assert.equal(lane, "origin_only");
  assert.equal(seen[0].headers.connection, "upgrade");
  assert.equal(seen[0].headers.upgrade, "websocket");
});

test("a non-ASCII value on a header the capsule gets is origin-only", async () => {
  const { origin } = recordingOrigin();
  const gateway = createEdgeGateway({ capsule: respond([served(200)]), origin });
  const headers = new Headers();
  headers.set("accept-language", "café");
  const { lane } = await gateway.handle(new Request("https://edge.test/x", { headers }));
  assert.equal(lane, "origin_only");
});

test("a non-ASCII value on a dropped header does not block the capsule", async () => {
  const { origin } = recordingOrigin();
  const gateway = createEdgeGateway({ capsule: respond([served(200)]), origin });
  const headers = new Headers();
  headers.set("x-name", "café");
  const { lane } = await gateway.handle(new Request("https://edge.test/x", { headers }));
  assert.equal(lane, "edge");
});

test("the request frame drops proxy assertions and keeps negotiation headers", () => {
  const frame = requestFrame({
    method: "GET",
    uri: "/x",
    headers: [
      ["Cf-Access-Jwt-Assertion", "ey.cf"],
      ["X-Amzn-Oidc-Data", "ey.alb"],
      ["X-Ms-Client-Principal", "ey.azure"],
      ["X-Goog-Iap-Jwt-Assertion", "ey.iap"],
      ["X-Forwarded-User", "ada"],
      ["X-Forwarded-Host", "edge.test"],
      ["Host", "internal.example"],
      ["Accept", "text/html"],
      ["If-None-Match", '"v1"'],
      ["Range", "bytes=0-9"],
    ],
  });
  assert.deepEqual(frame.headers, [
    ["accept", "text/html"],
    ["if-none-match", '"v1"'],
    ["range", "bytes=0-9"],
  ]);
});

test("the gateway is the first proxy: forwarded headers are its own", async () => {
  const { origin, seen } = recordingOrigin();
  const gateway = createEdgeGateway({
    capsule: respond([declined("unknown_route")]),
    origin,
    clientIp: () => "203.0.113.7",
  });
  await gateway.handle(
    new Request("https://edge.test/x", {
      headers: {
        "x-forwarded-for": "10.0.0.1",
        "x-forwarded-host": "evil.test",
        "x-forwarded-proto": "http",
        forwarded: "for=10.0.0.1",
        "x-real-ip": "10.0.0.1",
        "keep-alive": "timeout=5",
        connection: "x-drop-me",
        "x-drop-me": "1",
        te: "trailers",
      },
    }),
  );
  const headers = seen[0].headers;
  assert.equal(headers["x-forwarded-for"], "203.0.113.7");
  assert.equal(headers["x-forwarded-host"], "edge.test");
  assert.equal(headers["x-forwarded-proto"], "https");
  for (const gone of ["forwarded", "x-real-ip", "keep-alive", "connection", "x-drop-me", "te"]) {
    assert.equal(headers[gone], undefined, gone);
  }
});

test("a dot segment or a backslash is refused, never forwarded", () => {
  assert.ok(isSafePath("/a/b?c=../d"));
  for (const path of ["/a/../b", "/a/./b", "/a/%2e%2E/b", "/a/%2e", "a/b", "/a\\b"]) {
    assert.equal(isSafePath(path), false, path);
  }
});

// ── kv ───────────────────────────────────────────────────────────────

test("kv may be a Map, a function, or a Workers-style binding", async () => {
  const capsule = respond([JSON.stringify({ op: "kv_get", key: "k" }) + "\n", served(200)]);
  const workersKv = {
    reads: [],
    async get(key, type) {
      this.reads.push([key, type]);
      return new TextEncoder().encode("v").buffer;
    },
  };
  for (const kv of [new Map([["k", "v"]]), async () => "v", workersKv]) {
    const gateway = createEdgeGateway({ capsule, origin: () => assert.fail("not asked"), kv });
    const { lane } = await gateway.handle(new Request("https://edge.test/x"));
    assert.equal(lane, "edge");
  }
  assert.deepEqual(workersKv.reads, [["k", "arrayBuffer"]]);
});

test("a failing kv read is a miss, not an error", async () => {
  const capsule = new Capsule(
    respond([JSON.stringify({ op: "kv_get", key: "k" }) + "\n", served(200)]),
  );
  const outcome = await capsule.run(
    { method: "GET", uri: "/", headers: [] },
    { kv: async () => { throw new Error("kv is down"); } },
  );
  assert.equal(outcome.kind, "served");
});

test("preload reads keys before the first run", async () => {
  const reads = [];
  const capsule = new Capsule(
    respond([JSON.stringify({ op: "kv_get", key: "k" }) + "\n", served(200)]),
  );
  await capsule.run(
    { method: "GET", uri: "/", headers: [] },
    { kv: async (key) => (reads.push(key), "v"), preload: ["k", "k"] },
  );
  assert.deepEqual(reads, ["k"]);
});

// ── identity ─────────────────────────────────────────────────────────

test("identity claims cross the wire; a resolver failure goes to the origin", async () => {
  const capsule = respond([served(200)]);
  let frame = null;
  const original = Capsule.prototype.run;
  Capsule.prototype.run = function (request, options) {
    frame = request;
    return original.call(this, request, options);
  };
  try {
    const gateway = createEdgeGateway({
      capsule,
      origin: () => assert.fail("not asked"),
      identity: async () => ({ user_id: "u-7", roles: ["reader"] }),
    });
    await gateway.handle(new Request("https://edge.test/me"));
    assert.deepEqual(frame.identity, { user_id: "u-7", roles: ["reader"] });
  } finally {
    Capsule.prototype.run = original;
  }
  const { origin, seen } = recordingOrigin();
  const failing = createEdgeGateway({
    capsule,
    origin,
    identity: async () => { throw new Error("session store down"); },
  });
  const { lane } = await failing.handle(new Request("https://edge.test/me"));
  assert.equal(lane, "fallthrough");
  assert.equal(seen.length, 1);
});

// ── a URL origin over real HTTP ──────────────────────────────────────

function listen(handler) {
  return new Promise((resolve) => {
    const server = createServer(handler);
    server.listen(0, "127.0.0.1", () => resolve(server));
  });
}

test("a URL origin: no redirects followed, hop-by-hop stripped, headers probed", async () => {
  const seen = [];
  let probes = 0;
  const server = await listen((request, response) => {
    seen.push({ url: request.url, headers: request.headers });
    if (request.url === "/") {
      probes += 1;
      response.writeHead(200, {
        "x-frame-options": "DENY",
        "x-content-type-options": "nosniff",
        "content-security-policy": `script-src 'nonce-${probes}'`,
        "access-control-allow-origin": "https://per-route.test",
      });
      return response.end("home");
    }
    if (request.url === "/moved") {
      response.writeHead(302, { location: "/elsewhere", "keep-alive": "timeout=5" });
      return response.end();
    }
    response.writeHead(200, { "content-type": "text/plain" });
    response.end("origin");
  });
  const base = `http://127.0.0.1:${server.address().port}`;
  try {
    const gateway = createEdgeGateway({
      capsule: respond([declined("unknown_route")]),
      origin: base + "/",
      probeOrigin: true,
    });
    const moved = await gateway.fetch(new Request("https://edge.test/moved"));
    assert.equal(moved.status, 302);
    assert.equal(moved.headers.get("location"), "/elsewhere");
    assert.equal(moved.headers.get("keep-alive"), null);
    assert.equal(seen.at(-1).headers["x-forwarded-host"], "edge.test");

    const edge = createEdgeGateway({
      capsule: respond([served(200, [], "edge")]),
      origin: base,
      probeOrigin: true,
    });
    const first = await edge.fetch(new Request("https://edge.test/a"));
    await edge.fetch(new Request("https://edge.test/b"));
    assert.equal(first.headers.get("x-frame-options"), "DENY");
    assert.equal(first.headers.get("x-content-type-options"), "nosniff");
    // A nonce changes between probes and CORS can differ per route: neither
    // is copied.
    assert.equal(first.headers.get("content-security-policy"), null);
    assert.equal(first.headers.get("access-control-allow-origin"), null);
    assert.equal(probes, 2, "two probe GETs, once per gateway");
  } finally {
    server.close();
  }
});

test("an unreachable URL origin is a 502", async () => {
  const gateway = createEdgeGateway({
    capsule: respond([declined("unknown_route")]),
    origin: "http://127.0.0.1:9",
  });
  const response = await gateway.fetch(new Request("https://edge.test/x"));
  assert.equal(response.status, 502);
});

/// An unreachable URL origin behind a capsule that declines.
const deadOrigin = () =>
  createEdgeGateway({
    capsule: respond([declined("unknown_route")]),
    origin: "http://127.0.0.1:9",
  });

test("a browser gets the styled page for a 502", async () => {
  for (const accept of [
    "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8",
    "application/json, TEXT/HTML ; q=0.5",
  ]) {
    for (const method of ["GET", "POST"]) {
      const response = await deadOrigin().fetch(
        new Request("https://edge.test/x", { method, headers: { accept } }),
      );
      assert.equal(response.status, 502, accept);
      assert.equal(response.headers.get("content-type"), "text/html; charset=utf-8", accept);
      const page = await response.text();
      assert.ok(page.startsWith("<!DOCTYPE html>"), page);
      assert.match(page, /<h1>Bad Gateway<\/h1>/);
      assert.match(page, /the origin did not answer/);
      assert.match(page, /--bg:/);
      // The origin is down, so the page can load nothing from it.
      assert.doesNotMatch(page, /<link|<script| src=/);
    }
  }
});

test("a client that does not name html gets plain text for a 502", async () => {
  for (const accept of [null, "*/*", "application/json", "text/html;q=0", "text/html; Q=0.0"]) {
    const response = await deadOrigin().fetch(
      new Request("https://edge.test/x", { headers: accept === null ? {} : { accept } }),
    );
    assert.equal(response.status, 502, accept);
    assert.equal(response.headers.get("content-type"), "text/plain; charset=utf-8", accept);
    assert.equal(await response.text(), "bad gateway\n");
  }
});

test("a refused path and an upgrade get the styled page too", async () => {
  const headers = { accept: "text/html" };
  // `Request` resolves `\` and dot segments in an https URL, so the refused
  // path needs a URL scheme that keeps them.
  const refused = await deadOrigin().handle({
    url: "edge://edge.test/a\\b",
    method: "GET",
    headers: new Headers(headers),
  });
  assert.equal(refused.lane, "refused");
  assert.equal(refused.response.status, 400);
  assert.match(await refused.response.text(), /<h1>Bad Request<\/h1>/);

  const upgrade = await deadOrigin().fetch(
    new Request("https://edge.test/ws", {
      headers: { ...headers, connection: "Upgrade", upgrade: "websocket" },
    }),
  );
  assert.equal(upgrade.status, 501);
  const page = await upgrade.text();
  assert.match(page, /<h1>Not Implemented<\/h1>/);
  assert.match(page, /cannot forward an upgrade/);
});

test("onLane sees every answer, and a throwing hook changes nothing", async () => {
  const lanes = [];
  const gateway = createEdgeGateway({
    capsule: respond([served(200)]),
    origin: () => new Response("o"),
    onLane: ({ lane }) => {
      lanes.push(lane);
      throw new Error("a broken logger");
    },
  });
  const response = await gateway.fetch(new Request("https://edge.test/x"));
  assert.equal(response.status, 200);
  assert.deepEqual(lanes, ["edge"]);
});

// ── review regressions ───────────────────────────────────────────────

test("a multi-MB base64 body decodes; malformed base64 is still refused", () => {
  assert.equal(decodeBase64("AAAA".repeat(1_250_000)).length, 3_750_000);
  assert.deepEqual([...decodeBase64("aGk=")], [104, 105]);
  for (const bad of ["aGk", "a Gk=", "aG=k", "aGk==", "====", "aGk*"]) {
    assert.throws(() => decodeBase64(bad), bad);
  }
});

test("a multi-MB capsule body is served, not refused as malformed", async () => {
  const body = "x".repeat(3_000_000);
  const gateway = createEdgeGateway({
    capsule: respond([served(200, [], body)]),
    origin: () => assert.fail("the origin is not asked"),
  });
  const { response, lane } = await gateway.handle(new Request("https://edge.test/big"));
  assert.equal(lane, "edge");
  assert.equal((await response.text()).length, body.length);
});

test("a stalled origin probe times out and does not stall the edge lane", async () => {
  const server = await listen(() => {}); // never answers
  const base = `http://127.0.0.1:${server.address().port}`;
  // Count probe attempts at the gateway, not at the server. The timeout can
  // abort a probe before its request reaches the server (seen on Windows).
  let probes = 0;
  const realFetch = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    if (String(input instanceof Request ? input.url : input).startsWith(base)) probes += 1;
    return realFetch(input, init);
  };
  try {
    // A request that waited on a probe would take the whole timeout. The
    // timeout is long enough that a request that does not wait stays well
    // under it on a loaded runner; 100 ms was not (macOS, x86-64).
    const probeTimeoutMs = 1000;
    const gateway = createEdgeGateway({
      capsule: respond([served(200, [], "edge")]),
      origin: base,
      probeOrigin: true,
      probeTimeoutMs,
    });
    const started = Date.now();
    const first = await gateway.fetch(new Request("https://edge.test/a"));
    assert.equal(await first.text(), "edge");
    assert.ok(Date.now() - started < probeTimeoutMs + 2000, "bounded by the probe timeout");
    // Inside the retry window the next request does not probe again.
    const again = Date.now();
    await gateway.fetch(new Request("https://edge.test/b"));
    assert.ok(Date.now() - again < probeTimeoutMs, "the next request does not wait on a probe");
    assert.equal(probes, 1);
  } finally {
    globalThis.fetch = realFetch;
    server.closeAllConnections();
    server.close();
  }
});

test("a compressed origin answer is not forwarded as plain bytes labelled gzip", async () => {
  const server = await listen((request, response) => {
    const body = gzipSync("origin answer");
    response.writeHead(200, { "content-encoding": "gzip", "content-length": body.length });
    response.end(body);
  });
  const base = `http://127.0.0.1:${server.address().port}`;
  try {
    const gateway = createEdgeGateway({ capsule: respond([declined("unknown_route")]), origin: base });
    const response = await gateway.fetch(new Request("https://edge.test/x"));
    assert.equal(await response.text(), "origin answer");
    assert.equal(response.headers.get("content-encoding"), null);
    assert.equal(response.headers.get("content-length"), null);
  } finally {
    server.close();
  }
});

test("an upgrade to a URL origin off Workers is a plain 501, never sent", async () => {
  let reached = 0;
  const server = await listen(() => {
    reached += 1;
  });
  server.on("upgrade", () => {
    reached += 1;
  });
  const base = `http://127.0.0.1:${server.address().port}`;
  try {
    const gateway = createEdgeGateway({ capsule: respond([served(200)]), origin: base });
    const { response, lane } = await gateway.handle(
      new Request("https://edge.test/ws", { headers: { connection: "Upgrade", upgrade: "websocket" } }),
    );
    assert.equal(lane, "origin_only");
    assert.equal(response.status, 501);
    assert.match(await response.text(), /cannot forward an upgrade/);
    assert.equal(reached, 0);
  } finally {
    server.close();
  }
});
