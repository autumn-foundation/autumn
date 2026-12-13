// The Durable Object store and the publish route, under `node --test`.
//
// `sqliteStorage` stands in for a Durable Object's `ctx.storage` over
// `node:sqlite`, so the SQL runs on a real SQLite. The edge-conformance job
// runs the same class in workerd. `cargo test -p autumn-edge --features
// host --test js_host` runs this file.
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";

import {
  Capsule,
  createEdgeGateway,
  durableObjectKv,
  durableObjectSessions,
  EDGE_PUBLISH_PATH,
  EdgeStore,
  handlePublish,
  isShardName,
  PUBLISH_MAX_ENTRIES,
  PUBLISH_MAX_SKEW_SECONDS,
  PUBLISH_MAX_VALUE_BYTES,
  PUBLISH_SIGNATURE_HEADER,
  SESSION_KEY_PREFIX,
  sessionCookieId,
  sessionIdentity,
  sessionKey,
  PUBLISH_TIMESTAMP_HEADER,
  signPublish,
  subdomainShard,
} from "../autumn-edge-host.mjs";

import { respond } from "./capsules.mjs";

/// `ctx.storage` over `node:sqlite`: `sql.exec` returns a cursor with
/// `toArray()` and `rowsWritten`; `transactionSync` rolls back on a throw.
function sqliteStorage() {
  const db = new DatabaseSync(":memory:");
  const bind = (value) => (value instanceof ArrayBuffer ? new Uint8Array(value) : value);
  return {
    sql: {
      exec(query, ...bindings) {
        const statement = db.prepare(query);
        const args = bindings.map(bind);
        if (/^\s*select/i.test(query)) {
          const rows = statement.all(...args);
          return { toArray: () => rows, rowsWritten: 0 };
        }
        const { changes } = statement.run(...args);
        return { toArray: () => [], rowsWritten: Number(changes) };
      },
    },
    transactionSync(callback) {
      db.exec("BEGIN");
      try {
        const out = callback();
        db.exec("COMMIT");
        return out;
      } catch (err) {
        db.exec("ROLLBACK");
        throw err;
      }
    },
  };
}

/// A Durable Object namespace whose objects are `EdgeStore`s, one per name,
/// reached through async calls as RPC is.
function fakeNamespace() {
  const objects = new Map();
  return {
    objects,
    idFromName: (name) => ({ name }),
    get({ name }) {
      if (!objects.has(name)) objects.set(name, new EdgeStore(sqliteStorage()));
      const store = objects.get(name);
      return {
        read: async (key) => store.read(key),
        publish: async (batch) => store.publish(batch),
      };
    },
  };
}

const text = (bytes) => (bytes === null ? null : new TextDecoder().decode(bytes));
const SECRET = "edge-secret";
const NOW = 1765290000;

async function publishRequest(payload, { secret = SECRET, timestamp = NOW, signature } = {}) {
  const body = typeof payload === "string" ? payload : JSON.stringify(payload);
  const headers = {
    [PUBLISH_TIMESTAMP_HEADER]: String(timestamp),
    [PUBLISH_SIGNATURE_HEADER]: signature ?? (await signPublish(secret, timestamp, body)),
  };
  return new Request(`https://edge.test${EDGE_PUBLISH_PATH}`, { method: "POST", headers, body });
}

const entry = (key, value) => ({ key, value_b64: value === null ? null : btoa(value) });

// ── the store ────────────────────────────────────────────────────────

test("a publish is read back, and a miss is null", () => {
  const store = new EdgeStore(sqliteStorage());
  assert.deepEqual(store.publish({ version: 1, entries: [{ key: "k", value: "v" }] }), {
    written: 1,
    stale: 0,
  });
  assert.equal(text(store.read("k")), "v");
  assert.equal(store.read("absent"), null);
});

test("an older version is skipped; an equal one writes again", () => {
  const store = new EdgeStore(sqliteStorage());
  store.publish({ version: 5, entries: [{ key: "k", value: "five" }] });
  assert.deepEqual(store.publish({ version: 4, entries: [{ key: "k", value: "four" }] }), {
    written: 0,
    stale: 1,
  });
  assert.equal(text(store.read("k")), "five");
  store.publish({ version: 5, entries: [{ key: "k", value: "five again" }] });
  assert.equal(text(store.read("k")), "five again");
});

test("a delete is a tombstone, so an older publish cannot bring the key back", () => {
  const store = new EdgeStore(sqliteStorage());
  store.publish({ version: 1, entries: [{ key: "k", value: "v" }] });
  store.publish({ version: 2, entries: [{ key: "k", value: null }] });
  assert.equal(store.read("k"), null);
  store.publish({ version: 1, entries: [{ key: "k", value: "v" }] });
  assert.equal(store.read("k"), null);
});

test("a publish is all or nothing", () => {
  const store = new EdgeStore(sqliteStorage());
  assert.throws(() =>
    store.publish({ version: 1, entries: [{ key: "a", value: "1" }, { key: "b", value: 7 }] }),
  );
  assert.equal(store.read("a"), null);
  assert.throws(() => store.publish({ version: -1, entries: [] }), TypeError);
  assert.throws(() => store.publish({ version: 2 ** 53, entries: [] }), TypeError);
});

// ── shards ───────────────────────────────────────────────────────────

test("a shard name follows the fleet's tenant id rule", () => {
  for (const good of ["acme", "a", "0-team_x", "a".repeat(128)]) assert.ok(isShardName(good), good);
  for (const bad of ["", "Acme", "-a", "_a", "a.b", "a/b", "a".repeat(129), null, 7]) {
    assert.ok(!isShardName(bad), String(bad));
  }
});

test("the subdomain shard matches the origin's subdomain tenancy", () => {
  assert.equal(subdomainShard("acme.example.com", "example.com"), "acme");
  assert.equal(subdomainShard("ACME.Example.com:8443", "example.com"), "acme");
  assert.equal(subdomainShard("a.b.example.com", "example.com"), "a");
  assert.equal(subdomainShard("example.com", "example.com"), null);
  assert.equal(subdomainShard("acme.other.com", "example.com"), null);
  assert.equal(subdomainShard("evilexample.com", "example.com"), null);
  assert.equal(subdomainShard("acme.example.com"), "acme");
  assert.equal(subdomainShard("acme.localhost"), "acme");
  assert.equal(subdomainShard("example.com"), null);
  assert.equal(subdomainShard("10.0.0.1"), null);
  assert.equal(subdomainShard("[::1]:80"), null);
  assert.equal(subdomainShard("bad_.x.example.com", "x.example.com"), "bad_");
  assert.equal(subdomainShard("_bad.example.com", "example.com"), null);
});

// ── the publish route ────────────────────────────────────────────────

test("the signature matches the fixed vectors the origin publisher uses", async () => {
  // The same vectors are in autumn-plugin-cloudflare's publisher tests.
  const body =
    '{"shard":"acme","version":1,"entries":[{"key":"greeting","value_b64":"aGVsbG8="}]}';
  assert.equal(
    await signPublish("edge-secret", 1765290000, body),
    "v1=dafefbd069dff29e076ea3fb2962b098ab222a5e96fbc60940333c440623a4ca",
  );
  assert.equal(
    await signPublish("s", 0, ""),
    "v1=2572e102ebbc88d57bc0ef48471ee28bb7fc8c6e9c0558b3c8e5d276f84ac9c3",
  );
});

test("a signed publish lands in its shard's object and the gateway reads it", async () => {
  const namespace = fakeNamespace();
  const response = await handlePublish(
    await publishRequest({ shard: "acme", version: 3, entries: [entry("k", "v"), entry("d", null)] }),
    { secret: SECRET, namespace, now: NOW },
  );
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { written: 2, stale: 0 });
  assert.deepEqual([...namespace.objects.keys()], ["acme"]);
  assert.equal(text(await durableObjectKv(namespace, "acme")("k")), "v");
  assert.equal(await durableObjectKv(namespace, "other")("k"), null);
});

test("a publish is refused unless it is signed, fresh and well formed", async () => {
  const namespace = fakeNamespace();
  const good = { shard: "acme", version: 1, entries: [entry("k", "v")] };
  const cases = [
    [await publishRequest(good, { secret: "wrong" }), 401],
    [await publishRequest(good, { timestamp: NOW - PUBLISH_MAX_SKEW_SECONDS - 1 }), 401],
    [await publishRequest(good, { timestamp: NOW + PUBLISH_MAX_SKEW_SECONDS + 1 }), 401],
    [await publishRequest(good, { signature: "v1=zz" }), 401],
    [await publishRequest(good, { signature: "dafe" }), 401],
    [await publishRequest("not json"), 400],
    [await publishRequest({ ...good, shard: "Acme" }), 400],
    [await publishRequest({ ...good, version: -1 }), 400],
    [await publishRequest({ ...good, version: 1.5 }), 400],
    [await publishRequest({ ...good, entries: [{ key: "", value_b64: null }] }), 400],
    [await publishRequest({ ...good, entries: [{ key: "k", value_b64: "%%" }] }), 400],
    [await publishRequest({ ...good, entries: [{ key: "k".repeat(513), value_b64: null }] }), 400],
    [
      await publishRequest({
        ...good,
        entries: Array.from({ length: PUBLISH_MAX_ENTRIES + 1 }, (_, i) => entry(`k${i}`, null)),
      }),
      400,
    ],
    [new Request(`https://edge.test${EDGE_PUBLISH_PATH}`), 405],
  ];
  for (const [request, status] of cases) {
    const response = await handlePublish(request, { secret: SECRET, namespace, now: NOW });
    assert.equal(response.status, status, await response.text());
  }
  assert.equal(namespace.objects.size, 0);
});

test("a value over the row limit is a 400, not a retryable 503", async () => {
  const namespace = fakeNamespace();
  const sized = (bytes) => ({
    shard: "acme",
    version: 1,
    entries: [{ key: "big", value_b64: Buffer.alloc(bytes, 7).toString("base64") }],
  });
  const over = await handlePublish(await publishRequest(sized(PUBLISH_MAX_VALUE_BYTES + 1)), {
    secret: SECRET,
    namespace,
    now: NOW,
  });
  assert.equal(over.status, 400, await over.text());
  assert.equal(namespace.objects.size, 0);
  const at = await handlePublish(await publishRequest(sized(PUBLISH_MAX_VALUE_BYTES)), {
    secret: SECRET,
    namespace,
    now: NOW,
  });
  assert.equal(at.status, 200, await at.text());
});

test("with no secret set, publishing is off", async () => {
  const request = await publishRequest({ shard: "acme", version: 1, entries: [] });
  for (const secret of [undefined, ""]) {
    const response = await handlePublish(request.clone(), { secret, namespace: fakeNamespace(), now: NOW });
    assert.equal(response.status, 404);
  }
});

test("a store failure is a 503, so the publisher retries", async () => {
  const namespace = {
    idFromName: (name) => name,
    get: () => ({ publish: async () => { throw new Error("object reset"); } }),
  };
  const response = await handlePublish(
    await publishRequest({ shard: "acme", version: 1, entries: [] }),
    { secret: SECRET, namespace, now: NOW },
  );
  assert.equal(response.status, 503);
});

// ── the gateway, per tenant ──────────────────────────────────────────

test("kvFor picks a KV source per request; null or a throw is no kv", async () => {
  const kvGet = JSON.stringify({ op: "kv_get", key: "k" }) + "\n";
  const served = JSON.stringify({ op: "response", status: 200, headers: [], body_b64: "" }) + "\n";
  const capsule = respond([kvGet, served]);
  const reads = [];
  const gateway = createEdgeGateway({
    capsule,
    origin: () => assert.fail("not asked"),
    kvFor: (request) => {
      const shard = subdomainShard(new URL(request.url).hostname, "example.com");
      if (shard === "boom") throw new Error("no store");
      return shard ? async (key) => (reads.push([shard, key]), "v") : null;
    },
  });
  for (const host of ["acme.example.com", "globex.example.com", "example.com", "boom.example.com"]) {
    const { lane } = await gateway.handle(new Request(`https://${host}/x`));
    assert.equal(lane, "edge");
  }
  assert.deepEqual(reads, [
    ["acme", "k"],
    ["globex", "k"],
  ]);
});

// ── edge identity from the store ─────────────────────────────────────

const SID = "0b7c8a52-3f1e-4c1d-9a55-7d2b9e6f1a10";
const withCookie = (cookie) =>
  new Request("https://acme.example.com/", cookie === null ? {} : { headers: { cookie } });

test("the session cookie id is the part before the signature", () => {
  assert.equal(sessionCookieId(withCookie(`autumn.sid=${SID}.deadbeef`)), SID);
  assert.equal(sessionCookieId(withCookie(`a=b; autumn.sid=${SID}; c=d`)), SID);
  assert.equal(sessionCookieId(withCookie(`sid=${SID}`), "sid"), SID);
  assert.equal(sessionCookieId(withCookie(null)), null);
  assert.equal(sessionCookieId(withCookie("other=1")), null);
  assert.equal(sessionCookieId(withCookie("autumn.sid=")), null);
  assert.equal(sessionCookieId(withCookie("autumn.sid=a/b")), null);
  assert.equal(sessionCookieId(withCookie(`autumn.sid=${"a".repeat(129)}`)), null);
  // Two cookies of the same name are ambiguous.
  assert.equal(sessionCookieId(withCookie(`autumn.sid=${SID}; autumn.sid=other`)), null);
});

test("a session key is the hex SHA-256 of the id", async () => {
  assert.equal(
    await sessionKey("abc"),
    `${SESSION_KEY_PREFIX}ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad`,
  );
});

async function sessionStore(records) {
  const namespace = fakeNamespace();
  const stub = namespace.get(namespace.idFromName("acme"));
  const entries = [];
  for (const [id, record] of Object.entries(records)) {
    entries.push({
      key: await sessionKey(id),
      value: record === null ? null : JSON.stringify(record),
    });
  }
  await stub.publish({ version: 1, entries });
  return namespace;
}

const resolver = (namespace, now = NOW) =>
  sessionIdentity({
    sessionsFor: (request) =>
      new URL(request.url).hostname.startsWith("acme.")
        ? durableObjectSessions(namespace, "acme")
        : null,
    now: () => now,
  });

test("a live session record gives only the user id and the roles", async () => {
  const namespace = await sessionStore({
    [SID]: { user_id: "user-7", roles: ["reader"], expires_at: NOW + 60, email: "x@example.com" },
  });
  const identity = resolver(namespace);
  assert.deepEqual(await identity(withCookie(`autumn.sid=${SID}.sig`)), {
    user_id: "user-7",
    roles: ["reader"],
  });
  // A request for another tenant reads another store, so the cookie misses.
  const globex = new Request("https://globex.example.com/", {
    headers: { cookie: `autumn.sid=${SID}` },
  });
  assert.equal(await identity(globex), null);
});

test("an absent, expired, malformed or deleted record is no identity", async () => {
  const ids = ["a1", "a2", "a3", "a4", "a5", "a6"];
  const namespace = await sessionStore({
    a1: { user_id: "u", roles: [], expires_at: NOW },
    a2: { user_id: "", roles: [], expires_at: NOW + 60 },
    a3: { user_id: "u", roles: [1], expires_at: NOW + 60 },
    a4: { user_id: "u", roles: [], expires_at: "later" },
    a5: null,
  });
  await namespace.get(namespace.idFromName("acme")).publish({
    version: 1,
    entries: [{ key: await sessionKey("a6"), value: "not json" }],
  });
  const identity = resolver(namespace);
  for (const id of [...ids, "missing"]) {
    assert.equal(await identity(withCookie(`autumn.sid=${id}`)), null, id);
  }
  assert.equal(await identity(withCookie(null)), null);
});

test("a sign-out tombstone ends the session at the edge", async () => {
  const namespace = await sessionStore({
    [SID]: { user_id: "user-7", roles: [], expires_at: NOW + 60 },
  });
  const identity = resolver(namespace);
  assert.notEqual(await identity(withCookie(`autumn.sid=${SID}`)), null);
  await namespace
    .get(namespace.idFromName("acme"))
    .publish({ version: 2, entries: [{ key: await sessionKey(SID), value: null }] });
  assert.equal(await identity(withCookie(`autumn.sid=${SID}`)), null);
});

test("a store failure throws, so the gateway goes to the origin", async () => {
  const identity = sessionIdentity({
    sessionsFor: () => async () => {
      throw new Error("store down");
    },
    now: () => NOW,
  });
  await assert.rejects(identity(withCookie(`autumn.sid=${SID}`)), /store down/);
  assert.throws(() => sessionIdentity({}), TypeError);
});

test("the capsule's kv cannot read a session record", async () => {
  const namespace = await sessionStore({
    [SID]: { user_id: "user-7", roles: [], expires_at: NOW + 60 },
  });
  const kv = durableObjectKv(namespace, "acme");
  assert.equal(await kv(await sessionKey(SID)), null);
});

test("the gateway gives the capsule the claims of the cookie's live session", async () => {
  const namespace = await sessionStore({
    [SID]: { user_id: "user-7", roles: ["reader"], expires_at: NOW + 60 },
  });
  const served = JSON.stringify({ op: "response", status: 200, headers: [], body_b64: "" }) + "\n";
  const frames = [];
  const original = Capsule.prototype.run;
  Capsule.prototype.run = function (request, options) {
    frames.push(request);
    return original.call(this, request, options);
  };
  try {
    const gateway = createEdgeGateway({
      capsule: respond([served]),
      origin: () => assert.fail("not asked"),
      identity: resolver(namespace),
    });
    const request = () => withCookie(`theme=dark; autumn.sid=${SID}.sig`);
    await gateway.handle(request());
    await namespace
      .get(namespace.idFromName("acme"))
      .publish({ version: 2, entries: [{ key: await sessionKey(SID), value: null }] });
    await gateway.handle(request());
  } finally {
    Capsule.prototype.run = original;
  }
  assert.deepEqual(frames[0].identity, { user_id: "user-7", roles: ["reader"] });
  assert.equal(frames[1].identity, null);
  for (const frame of frames) {
    const names = frame.headers.map(([name]) => name.toLowerCase());
    assert.ok(!names.includes("cookie"), "the capsule never sees the cookie");
  }
});
