// autumn-edge-host.mjs — the web-standard host for Autumn edge capsules.
//
// One ES module, no dependencies, no vendor SDK. It uses only what the
// WinterTC Minimum Common API guarantees — `WebAssembly`, `fetch`,
// `Request`/`Response`/`Headers`, `URL`, `TextEncoder`/`TextDecoder`,
// `atob`/`btoa` — so the same file runs inside a Cloudflare Worker, Deno,
// Bun, Vercel/Netlify edge functions and Node 18+. See ADR-0024.
//
// Two layers:
//
//   Capsule        — the reference host (`crates/autumn-edge/src/host.rs`) in
//                    JavaScript: the same WASI preview-1 shim, the same NDJSON
//                    dialogue (wire protocol v1), the same budgets, the same
//                    fixed clock and fixed-seed entropy. The edge-greeting
//                    conformance suite runs both hosts over one corpus and
//                    requires identical outcomes.
//   EdgeGateway    — `autumn_edge::gateway` + the edge node's forwarding
//                    rules over the Fetch API: GET/HEAD go to the capsule, the
//                    capsule's answer is checked, and every decline is
//                    forwarded to the origin unchanged.
//
// A KV store on an edge platform is asynchronous; a WASI call is not. The
// capsule asks for a key with a synchronous `fd_write`, so `Capsule.run`
// answers from a per-request snapshot and, on a key it does not hold yet,
// unwinds the instance, awaits the read, and runs the request again from the
// start. That replay is sound because the host makes a capsule deterministic:
// the clock is fixed, the entropy is fixed, and the only input is the frame.
// A request that reads N keys costs at most N + 1 instantiations.
//
// Experimental, like the wire protocol it speaks (issue #1790).

export const WIRE_VERSION = 1;

/// The response header a handler sets to decline (never reaches a client).
export const FALLTHROUGH_SENTINEL = "x-autumn-edge-fallthrough";

/// The only request headers that reach a capsule. This is an allowlist.
/// Identity-aware proxies add bearer assertions under names that a denylist
/// cannot know. Same list as `autumn_edge::wire::ALLOWED_REQUEST_HEADERS`.
export const ALLOWED_REQUEST_HEADERS = Object.freeze([
  "accept",
  "accept-charset",
  "accept-encoding",
  "accept-language",
  "cache-control",
  "if-match",
  "if-modified-since",
  "if-none-match",
  "if-range",
  "if-unmodified-since",
  "range",
  "user-agent",
]);

/// Headers that describe one connection or hop (RFC 9110 7.6.1 and 11.7).
export const HOP_BY_HOP = Object.freeze([
  "connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authentication-info",
  "proxy-authorization",
  "proxy-connection",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
]);

/// The origin's static security headers, copied onto edge responses by the
/// origin probe. Same list as `autumn_edge::conformance::SECURITY_HEADERS`.
export const SECURITY_HEADERS = Object.freeze([
  "permissions-policy",
  "referrer-policy",
  "strict-transport-security",
  "x-content-type-options",
  "x-frame-options",
  "x-xss-protection",
]);

export const FALLTHROUGH_REASONS = Object.freeze([
  "unknown_route",
  "method_not_edge_eligible",
  "missing_capability",
  "capsule_error",
]);

/// Same budgets as `autumn_edge::host`.
export const MEMORY_BUDGET_BYTES = 256 * 1024 * 1024;
export const STDOUT_LINE_BUDGET_BYTES = 64 * 1024 * 1024;
export const STDERR_BUDGET_BYTES = 1024 * 1024;
const STDERR_EXCERPT = 512;

/// Distinct KV keys one request may read before it falls through.
export const MAX_KV_ROUNDS = 32;

/// How long one origin header probe `GET` may take, and how long the gateway
/// serves edge responses without probed headers after a failed probe before
/// it probes again. A stalled origin must not stall the edge lane.
export const PROBE_TIMEOUT_MS = 5000;
export const PROBE_RETRY_MS = 30000;

const ERRNO = Object.freeze({ SUCCESS: 0, BADF: 8, INVAL: 28, NOSPC: 51, SPIPE: 70 });
const FDSTAT_SIZE = 24;
const RANDOM_SEED = 0x9e3779b97f4a7c15n;
const MASK64 = 0xffffffffffffffffn;

const encoder = new TextEncoder();
const lossy = new TextDecoder("utf-8");

// ── base64 ───────────────────────────────────────────────────────────

export function encodeBase64(bytes) {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

/// Standard base64 with padding, no whitespace. A loop, not a regex: a
/// repeated-group pattern overflows V8's regex stack on a multi-MB body.
function isStrictBase64(text) {
  if (text.length % 4 !== 0) return false;
  const padding = text.endsWith("==") ? 2 : text.endsWith("=") ? 1 : 0;
  for (let i = 0; i < text.length - padding; i++) {
    const c = text.charCodeAt(i);
    const alphabet =
      (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || (c >= 48 && c <= 57) || c === 43 || c === 47;
    if (!alphabet) return false;
  }
  return true;
}

/// Strict standard base64, as the Rust side decodes it: padding required,
/// no whitespace. Throws on anything else.
export function decodeBase64(text) {
  if (!isStrictBase64(text)) {
    throw new Error("invalid base64");
  }
  const binary = atob(text);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
}

// ── wire helpers ─────────────────────────────────────────────────────

/// Names lowercased, stably sorted by name: insertion order is kept within
/// a repeated name. Same as `autumn_edge::wire::canonicalize_headers`.
export function canonicalizeHeaders(pairs) {
  return pairs
    .map(([name, value]) => [String(name).toLowerCase(), String(value)])
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
}

/// Whether a request header of this name may reach a capsule. ASCII
/// case-insensitive, the same as `autumn_edge::wire::request_header_allowed`.
export function requestHeaderAllowed(name) {
  const ascii = String(name).replace(/[A-Z]/g, (c) => c.toLowerCase());
  return ALLOWED_REQUEST_HEADERS.includes(ascii);
}

/// Keep only `ALLOWED_REQUEST_HEADERS`. The order does not change.
export function allowedRequestHeaders(pairs) {
  return pairs.filter(([name]) => requestHeaderAllowed(name));
}

/// The host → guest `request` frame. `request` is
/// `{ method, uri, headers: [[name, value]], body?: Uint8Array, identity? }`.
export function requestFrame(request, capabilities = []) {
  const frame = {
    op: "request",
    wire_version: WIRE_VERSION,
    provided_capabilities: [...capabilities],
    method: request.method,
    uri: request.uri,
    headers: canonicalizeHeaders(allowedRequestHeaders(request.headers || [])),
    body_b64: encodeBase64(request.body || new Uint8Array(0)),
  };
  if (request.identity) {
    frame.identity = {
      user_id: String(request.identity.user_id),
      roles: (request.identity.roles || []).map(String),
    };
  }
  return frame;
}

export function fallthrough(reason, detail) {
  return { kind: "fallthrough", reason, detail };
}

/// An outcome as the guest frame that carries it — the shape the Rust
/// conformance suite parses with `from_line::<GuestFrame>`.
export function outcomeToFrame(outcome) {
  if (outcome.kind === "served") {
    const { status, headers, body } = outcome.response;
    return { op: "response", status, headers, body_b64: encodeBase64(body) };
  }
  return { op: "fallthrough", reason: outcome.reason, detail: outcome.detail };
}

const isPair = (pair) =>
  Array.isArray(pair) &&
  pair.length === 2 &&
  typeof pair[0] === "string" &&
  typeof pair[1] === "string";

/// Parse one guest line strictly, as `from_line::<GuestFrame>` does.
function parseGuestFrame(line) {
  const frame = JSON.parse(line);
  if (frame === null || typeof frame !== "object" || Array.isArray(frame)) {
    throw new Error("a frame must be a JSON object");
  }
  switch (frame.op) {
    case "kv_get":
      if (typeof frame.key !== "string") throw new Error("missing field `key`");
      return { op: "kv_get", key: frame.key };
    case "response": {
      const { status } = frame;
      if (!Number.isInteger(status) || status < 0 || status > 0xffff) {
        throw new Error("`status` must be a u16");
      }
      const headers = frame.headers === undefined ? [] : frame.headers;
      if (!Array.isArray(headers) || !headers.every(isPair)) {
        throw new Error("`headers` must be a list of [name, value] string pairs");
      }
      const body = frame.body_b64 === undefined ? "" : frame.body_b64;
      if (typeof body !== "string") throw new Error("`body_b64` must be a string");
      return {
        op: "response",
        response: { status, headers: headers.map(([n, v]) => [n, v]), body: decodeBase64(body) },
      };
    }
    case "fallthrough":
      if (!FALLTHROUGH_REASONS.includes(frame.reason)) {
        throw new Error(`unknown edge fallthrough reason \`${frame.reason}\``);
      }
      if (typeof frame.detail !== "string") throw new Error("missing field `detail`");
      return { op: "fallthrough", reason: frame.reason, detail: frame.detail };
    default:
      throw new Error(`unknown variant \`${frame.op}\``);
  }
}

// ── the capsule host ─────────────────────────────────────────────────

/// Thrown out of the guest to unwind it when it asks for a key the snapshot
/// does not hold yet. Never escapes `Capsule.run`.
class KvPending extends Error {
  constructor(key) {
    super(`kv key \`${key}\` is not loaded yet`);
    this.key = key;
  }
}

function toBytes(value) {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return encoder.encode(value);
  if (value instanceof Uint8Array) return value;
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  throw new TypeError("a kv value must be a string, bytes, null or undefined");
}

/// One read from a KV source: a function `(key) => value`, or an object with
/// `get(key, "arrayBuffer")` — a `Map`, or a Cloudflare Workers KV binding.
/// Any failure is a miss: `EdgeKv` is a non-authoritative accelerator.
async function readKv(kv, key) {
  try {
    const value = typeof kv === "function" ? await kv(key) : await kv.get(key, "arrayBuffer");
    return toBytes(value);
  } catch {
    return null;
  }
}

class HostState {
  constructor(lookup, kvProvided) {
    this.stdin = [];
    this.lineParts = [];
    this.lineLength = 0;
    this.stderr = [];
    this.stderrLength = 0;
    this.lookup = lookup;
    this.kvProvided = kvProvided;
    this.terminal = null;
    this.random = RANDOM_SEED;
  }

  feed(text) {
    this.stdin.push(encoder.encode(text));
  }

  takeStdin(length) {
    const parts = [];
    let taken = 0;
    while (taken < length && this.stdin.length > 0) {
      const head = this.stdin[0];
      const step = Math.min(length - taken, head.length);
      parts.push(head.subarray(0, step));
      if (step === head.length) this.stdin.shift();
      else this.stdin[0] = head.subarray(step);
      taken += step;
    }
    return concat(parts, taken);
  }

  onGuestLine(line) {
    if (this.terminal) return; // anything after the answer is noise
    let frame;
    try {
      frame = parseGuestFrame(line.replace(/[\r\n]+$/, ""));
    } catch (err) {
      this.terminal = fallthrough(
        "capsule_error",
        `the capsule emitted a malformed frame: ${messageOf(err)}`,
      );
      return;
    }
    if (frame.op === "kv_get") {
      const value = this.kvProvided ? this.lookup(frame.key) : null;
      this.feed(
        JSON.stringify({ op: "kv_value", value_b64: value ? encodeBase64(value) : null }) + "\n",
      );
    } else if (frame.op === "response") {
      this.terminal = { kind: "served", response: frame.response };
    } else {
      this.terminal = fallthrough(frame.reason, frame.detail);
    }
  }

  /// `false` once one line outgrows `STDOUT_LINE_BUDGET_BYTES`.
  writeStdout(bytes) {
    let start = 0;
    while (start < bytes.length) {
      const newline = bytes.indexOf(10, start);
      const end = newline === -1 ? bytes.length : newline;
      if (this.lineLength + (end - start) > STDOUT_LINE_BUDGET_BYTES) return false;
      this.lineParts.push(bytes.slice(start, end));
      this.lineLength += end - start;
      if (newline === -1) break;
      const line = concat(this.lineParts, this.lineLength);
      this.lineParts = [];
      this.lineLength = 0;
      this.onGuestLine(lossy.decode(line));
      start = newline + 1;
    }
    return true;
  }

  writeStderr(bytes) {
    const room = STDERR_BUDGET_BYTES - this.stderrLength;
    if (room <= 0) return;
    const kept = bytes.slice(0, room);
    this.stderr.push(kept);
    this.stderrLength += kept.length;
  }

  stderrExcerpt() {
    const text = lossy.decode(concat(this.stderr, this.stderrLength)).trim();
    return [...text].slice(0, STDERR_EXCERPT).join("");
  }

  /// SplitMix64, seeded like the reference host: the same bytes every run.
  nextRandomByte() {
    this.random = (this.random + 0x9e3779b97f4a7c15n) & MASK64;
    let z = this.random;
    z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & MASK64;
    z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & MASK64;
    return Number((z ^ (z >> 31n)) & 0xffn);
  }
}

function concat(parts, length) {
  if (parts.length === 1) return parts[0];
  const out = new Uint8Array(length);
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}

function messageOf(err) {
  return err && err.message ? err.message : String(err);
}

function capsuleError(state, detail) {
  const stderr = state.stderrExcerpt();
  return fallthrough("capsule_error", stderr ? `${detail} (stderr: ${stderr})` : detail);
}

/// The WASI preview-1 surface a capsule gets: exactly the reference host's,
/// with the same errno for every refusal. No `path_open`, no resolving
/// `fd_prestat_*`, no sockets — a capsule importing one fails to link.
function wasiImports(state, memoryOf) {
  // Guest pointers arrive as signed i32; a negative one is out of range, as
  // `usize::try_from` makes it on the Rust side.
  const inBounds = (memory, at, length) =>
    at >= 0 && length >= 0 && at + length <= memory.buffer.byteLength;
  const readU32 = (memory, at) =>
    inBounds(memory, at, 4) ? new DataView(memory.buffer).getUint32(at, true) : null;
  const writeBytes = (memory, at, bytes) => {
    if (!inBounds(memory, at, bytes.length)) return false;
    new Uint8Array(memory.buffer).set(bytes, at);
    return true;
  };
  const writeU32 = (memory, at, value) => {
    const bytes = new Uint8Array(4);
    new DataView(bytes.buffer).setUint32(0, value, true);
    return writeBytes(memory, at, bytes);
  };
  const iovec = (memory, base, index) => {
    if (base < 0) return null;
    const at = base + index * 8;
    const pointer = readU32(memory, at);
    const length = readU32(memory, at + 4);
    return pointer === null || length === null ? null : [pointer, length];
  };
  const twoZeroes = (first, second) => {
    const memory = memoryOf();
    if (!memory) return ERRNO.INVAL;
    return writeU32(memory, first, 0) && writeU32(memory, second, 0)
      ? ERRNO.SUCCESS
      : ERRNO.INVAL;
  };

  return {
    fd_read(fd, iovs, iovsLength, nread) {
      if (fd !== 0) return ERRNO.BADF;
      const memory = memoryOf();
      if (!memory) return ERRNO.INVAL;
      let total = 0;
      for (let index = 0; index < iovsLength; index++) {
        const vec = iovec(memory, iovs, index);
        if (!vec) return ERRNO.INVAL;
        const [pointer, length] = vec;
        const chunk = state.takeStdin(length);
        if (!writeBytes(memory, pointer, chunk)) return ERRNO.INVAL;
        total += chunk.length;
        if (total > 0xffffffff) return ERRNO.INVAL;
        if (chunk.length < length) break;
      }
      return writeU32(memory, nread, total) ? ERRNO.SUCCESS : ERRNO.INVAL;
    },

    fd_write(fd, iovs, iovsLength, nwritten) {
      if (fd !== 1 && fd !== 2) return ERRNO.BADF;
      const memory = memoryOf();
      if (!memory) return ERRNO.INVAL;
      let total = 0;
      for (let index = 0; index < iovsLength; index++) {
        const vec = iovec(memory, iovs, index);
        if (!vec) return ERRNO.INVAL;
        const [pointer, length] = vec;
        // Bounds first: `length` is guest-chosen.
        if (!inBounds(memory, pointer, length)) return ERRNO.INVAL;
        total += length;
        if (total > 0xffffffff) return ERRNO.INVAL;
        // A view, not a copy: the state copies what it keeps. The lookup a
        // `kv_get` line triggers may unwind from here (`KvPending`).
        const bytes = new Uint8Array(memory.buffer, pointer, length);
        if (fd === 2) state.writeStderr(bytes);
        else if (!state.writeStdout(bytes)) return ERRNO.NOSPC;
      }
      return writeU32(memory, nwritten, total) ? ERRNO.SUCCESS : ERRNO.INVAL;
    },

    random_get(pointer, length) {
      const memory = memoryOf();
      if (!memory) return ERRNO.INVAL;
      if (!inBounds(memory, pointer, length)) return ERRNO.INVAL;
      const bytes = new Uint8Array(length);
      for (let i = 0; i < length; i++) bytes[i] = state.nextRandomByte();
      return writeBytes(memory, pointer, bytes) ? ERRNO.SUCCESS : ERRNO.INVAL;
    },

    clock_time_get(_clock, _precision, out) {
      const memory = memoryOf();
      if (!memory) return ERRNO.INVAL;
      // Time stands still at the edge, as in the reference host.
      return writeBytes(memory, out, new Uint8Array(8)) ? ERRNO.SUCCESS : ERRNO.INVAL;
    },

    environ_get: () => ERRNO.SUCCESS,
    environ_sizes_get: twoZeroes,
    args_get: () => ERRNO.SUCCESS,
    args_sizes_get: twoZeroes,
    // Returns instead of throwing: the terminal frame decides the outcome.
    proc_exit() {},
    sched_yield: () => ERRNO.SUCCESS,
    fd_close: () => ERRNO.SUCCESS,
    fd_seek: () => ERRNO.SPIPE,

    fd_fdstat_get(fd, out) {
      if (fd < 0 || fd > 2) return ERRNO.BADF;
      const memory = memoryOf();
      if (!memory) return ERRNO.INVAL;
      const fdstat = new Uint8Array(FDSTAT_SIZE);
      fdstat[0] = 2; // character device: stdio is a pipe and nothing more
      return writeBytes(memory, out, fdstat) ? ERRNO.SUCCESS : ERRNO.INVAL;
    },

    // No preopened directories, ever.
    fd_prestat_get: () => ERRNO.BADF,
    fd_prestat_dir_name: () => ERRNO.BADF,
  };
}

/// A compiled capsule. Compile once per isolate; run once per request.
export class Capsule {
  /// `module` is a `WebAssembly.Module` (what a Workers `.wasm` import is).
  constructor(module) {
    if (!(module instanceof WebAssembly.Module)) {
      throw new TypeError("Capsule needs a WebAssembly.Module; use Capsule.load for bytes");
    }
    this.module = module;
  }

  /// From a `WebAssembly.Module`, bytes, a `Response`, or a promise of one.
  static async load(source) {
    const resolved = await source;
    if (resolved instanceof Capsule) return resolved;
    if (resolved instanceof WebAssembly.Module) return new Capsule(resolved);
    if (typeof Response !== "undefined" && resolved instanceof Response) {
      return new Capsule(await WebAssembly.compile(await resolved.arrayBuffer()));
    }
    return new Capsule(await WebAssembly.compile(toBytes(resolved)));
  }

  /// `module::name` of every import, for an allowlist check.
  imports() {
    return WebAssembly.Module.imports(this.module).map((i) => `${i.module}::${i.name}`);
  }

  /// Serve one request synchronously. `kv` is `(key) => Uint8Array | null`;
  /// it is only consulted when `capabilities` includes `"kv"`.
  runSync(request, { capabilities = [], kv = () => null } = {}) {
    const state = new HostState((key) => toBytes(kv(key)), capabilities.includes("kv"));
    state.feed(JSON.stringify(requestFrame(request, capabilities)) + "\n");

    let instance = null;
    const memoryOf = () => {
      const memory = instance && instance.exports.memory;
      return memory instanceof WebAssembly.Memory ? memory : null;
    };
    try {
      instance = new WebAssembly.Instance(this.module, {
        wasi_snapshot_preview1: wasiImports(state, memoryOf),
      });
    } catch (err) {
      if (err instanceof KvPending) throw err;
      return capsuleError(state, `the capsule could not be instantiated: ${messageOf(err)}`);
    }
    const memory = memoryOf();
    if (memory && memory.buffer.byteLength > MEMORY_BUDGET_BYTES) {
      return capsuleError(
        state,
        `the capsule could not be instantiated: its memory exceeds the ${MEMORY_BUDGET_BYTES}-byte budget`,
      );
    }
    const start = instance.exports._start;
    if (typeof start !== "function") {
      return capsuleError(
        state,
        "the capsule exports no `_start`; it must be built as a wasm32-wasip1 *command*",
      );
    }

    let trap = null;
    try {
      start();
    } catch (err) {
      if (err instanceof KvPending) throw err;
      trap = err;
    }
    if (state.terminal) return state.terminal;
    const grown = memoryOf();
    if (grown && grown.buffer.byteLength > MEMORY_BUDGET_BYTES) {
      return capsuleError(state, `the capsule outgrew its ${MEMORY_BUDGET_BYTES}-byte memory budget`);
    }
    return capsuleError(
      state,
      trap ? `the capsule trapped: ${messageOf(trap)}` : "the capsule exited without answering",
    );
  }

  /// Serve one request against an asynchronous KV source (see `readKv`):
  /// replay-on-miss over a per-request snapshot. `preload` names keys to
  /// read before the first run, which saves one instantiation per key.
  async run(request, { capabilities = [], kv = null, preload = [] } = {}) {
    const caps = [...capabilities];
    if (kv && !caps.includes("kv")) caps.push("kv");
    if (!kv) return this.runSync(request, { capabilities: caps });

    const snapshot = new Map();
    await Promise.all(
      [...new Set(preload)].map(async (key) => snapshot.set(key, await readKv(kv, key))),
    );
    const lookup = (key) => {
      if (snapshot.has(key)) return snapshot.get(key);
      throw new KvPending(key);
    };
    for (let round = 0; ; round++) {
      try {
        return this.runSync(request, { capabilities: caps, kv: lookup });
      } catch (err) {
        if (!(err instanceof KvPending)) throw err;
        if (round >= MAX_KV_ROUNDS) {
          return fallthrough(
            "capsule_error",
            `the capsule read more than ${MAX_KV_ROUNDS} distinct kv keys in one request`,
          );
        }
        snapshot.set(err.key, await readKv(kv, err.key));
      }
    }
  }
}

// ── the gateway ──────────────────────────────────────────────────────

const NO_BODY_STATUSES = [204, 205, 304];
const HEADER_VALUE = /^[\t\x20-\x7e]*$/;

function isUnsafeResponseHeader(name) {
  return name === "set-cookie" || name === FALLTHROUGH_SENTINEL || HOP_BY_HOP.includes(name);
}

/// Throws on a header `responseHeaders` may not set, as
/// `EdgeGateway::with_response_headers` panics on one.
export function checkResponseHeader(name) {
  const lower = String(name).toLowerCase();
  if (isUnsafeResponseHeader(lower) || lower === "content-length") {
    throw new Error(
      `cannot set \`${lower}\`: it changes framing, session or hop state, which the gateway checks on the capsule's response`,
    );
  }
}

function contentLengthFits(status, head, declared, bodyLength) {
  switch (status) {
    case 204:
      return false;
    case 205:
      return declared === 0;
    case 304:
      return true;
    default:
      return head || declared === bodyLength;
  }
}

/// The capsule's answer as a `Response`, or `null` when the gateway refuses
/// it — the same checks as `autumn_edge::gateway`: a status outside 200-599,
/// an invalid header, `set-cookie`, the sentinel, a hop-by-hop header, a body
/// on HEAD/204/205/304, or a `content-length` that does not fit.
export function intoResponse(response, head) {
  const { status, headers, body } = response;
  const noBody = head || NO_BODY_STATUSES.includes(status);
  if (status < 200 || status > 599 || (noBody && body.length > 0)) return null;
  const out = new Headers();
  let contentLength = null;
  for (const [rawName, value] of headers) {
    const name = rawName.toLowerCase();
    if (isUnsafeResponseHeader(name) || !HEADER_VALUE.test(value)) return null;
    if (name === "content-length") {
      const trimmed = value.trim();
      if (!/^\d+$/.test(trimmed)) return null;
      const declared = Number(trimmed);
      if (
        !contentLengthFits(status, head, declared, body.length) ||
        (contentLength !== null && contentLength !== declared)
      ) {
        return null;
      }
      contentLength = declared;
    }
    try {
      out.append(name, value);
    } catch {
      return null;
    }
  }
  return new Response(noBody ? null : body, { status, headers: out });
}

/// True when the path has no `.`/`..` segment (also as `%2e`) and no `\`.
export function isSafePath(target) {
  const path = target.split("?")[0];
  return (
    path.startsWith("/") &&
    !path.includes("\\") &&
    path.split("/").every((segment) => {
      const decoded = segment.toLowerCase().replaceAll("%2e", ".");
      return decoded !== "." && decoded !== "..";
    })
  );
}

function isUpgrade(headers) {
  return (
    headers.has("upgrade") &&
    (headers.get("connection") || "")
      .split(",")
      .some((token) => token.trim().toLowerCase() === "upgrade")
  );
}

/// The headers both lanes get. Hop-by-hop headers (and those `connection`
/// names) are removed; an upgrade keeps its pair. The gateway is the first
/// proxy: inbound `forwarded`, `x-real-ip` and `x-forwarded-*` are dropped
/// and set from what this request actually is.
function laneHeaders(request, url, clientIp) {
  const incoming = request.headers;
  const upgrade = isUpgrade(incoming) ? incoming.get("upgrade") : null;
  const named = (incoming.get("connection") || "")
    .split(",")
    .map((token) => token.trim().toLowerCase())
    .filter((token) => token && token !== "host");
  const drop = new Set([
    ...HOP_BY_HOP,
    ...named,
    "forwarded",
    "x-real-ip",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
  ]);
  const headers = new Headers();
  for (const [name, value] of incoming) {
    if (!drop.has(name)) headers.append(name, value);
  }
  if (upgrade) {
    headers.set("connection", "upgrade");
    headers.set("upgrade", upgrade);
  }
  headers.set("x-forwarded-proto", url.protocol.replace(/:$/, ""));
  headers.set("x-forwarded-host", incoming.get("host") || url.host);
  if (clientIp) headers.set("x-forwarded-for", clientIp);
  return { headers, upgrade };
}

function plain(status, text) {
  return new Response(text, { status, headers: { "content-type": "text/plain; charset=utf-8" } });
}

/// True when `accept` names `text/html` with a quality above zero. Same rule
/// as the Rust edge node.
function wantsHtml(headers) {
  return (headers.get("accept") || "").split(",").some((range) => {
    const [media, ...params] = range.split(";");
    return (
      media.trim().toLowerCase() === "text/html" &&
      params.every((param) => {
        const [name, value = ""] = param.split("=");
        return name.trim().toLowerCase() !== "q" || !(Number.parseFloat(value) <= 0);
      })
    );
  });
}

/// An error the gateway makes itself: the autumn-ui error page for a request
/// that names `text/html` in `accept`, else `text` as plain text.
///
/// `reason` and `message` go into the page as they are, so pass only literals
/// with no HTML in them.
function gatewayError(request, status, reason, message, text) {
  if (!wantsHtml(request.headers)) return plain(status, text);
  return new Response(errorPage(status, reason, message), {
    status,
    headers: { "content-type": "text/html; charset=utf-8" },
  });
}

/// A capsule in front of an origin, over the Fetch API.
///
/// Options:
///   capsule          a `WebAssembly.Module`, bytes, or a promise of either
///   origin           a base URL string (`https://origin.example.com`), or a
///                    function `(request) => Response | Promise<Response>`
///                    for an origin in the same process
///   kv               optional KV source: `(key) => value`, a `Map`, or a
///                    Workers KV binding. Provides the `kv` capability.
///   kvFor            optional `(request) => KV source | null`, called per
///                    request in place of `kv` (a per-tenant store). `null`
///                    or a throw means no `kv` capability for that request.
///   preload          KV keys to read before the first run
///   identity         optional `(request) => claims | null` resolving
///                    `{ user_id, roles }` after authoritative verification.
///                    A throw falls through to the origin.
///   responseHeaders  `[[name, value]]` set on every edge response
///   probeOrigin      copy the origin's static security headers (and a
///                    nonce-free CSP) from two `GET probePath`s, once
///   probePath        defaults to `/`
///   probeTimeoutMs   per probe `GET`; defaults to `PROBE_TIMEOUT_MS`
///   clientIp         `(request) => string | null` for `x-forwarded-for`
///                    (on Workers: `r => r.headers.get("cf-connecting-ip")`)
///   onLane           `({ lane, reason, request, response }) => void`
export function createEdgeGateway(options) {
  return new EdgeGateway(options);
}

export class EdgeGateway {
  constructor({
    capsule,
    origin,
    kv = null,
    kvFor = null,
    preload = [],
    identity = null,
    responseHeaders = [],
    probeOrigin = false,
    probePath = "/",
    probeTimeoutMs = PROBE_TIMEOUT_MS,
    clientIp = null,
    onLane = null,
  }) {
    if (!capsule) throw new TypeError("createEdgeGateway needs a `capsule`");
    if (typeof origin !== "function" && typeof origin !== "string") {
      throw new TypeError("createEdgeGateway needs an `origin` URL or function");
    }
    if (!probePath.startsWith("/")) throw new Error(`probePath \`${probePath}\` must start with \`/\``);
    for (const [name] of responseHeaders) checkResponseHeader(name);
    this.capsule = Capsule.load(capsule);
    this.origin = typeof origin === "string" ? origin.replace(/\/+$/, "") : origin;
    this.kv = kv;
    this.kvFor = kvFor;
    this.preload = preload;
    this.identity = identity;
    this.responseHeaders = responseHeaders.map(([n, v]) => [String(n).toLowerCase(), String(v)]);
    this.probe = probeOrigin && typeof origin === "string" ? null : Promise.resolve([]);
    this.probePath = probePath;
    this.probeTimeoutMs = probeTimeoutMs;
    this.probeRetryAt = 0;
    this.clientIp = clientIp;
    this.onLane = onLane;
  }

  /// The `Response` for `request`.
  async fetch(request) {
    return (await this.handle(request)).response;
  }

  /// `{ response, lane, reason }`. `lane` is `"edge"`, `"fallthrough"` (with
  /// the capsule's `reason`), `"origin_only"` (the capsule was not asked), or
  /// `"refused"` (a 400 for a path the gateway will not forward).
  async handle(request) {
    const result = await this.route(request);
    if (this.onLane) {
      try {
        this.onLane({ ...result, request });
      } catch {
        // a logging hook never changes the answer
      }
    }
    return result;
  }

  async route(request) {
    const url = new URL(request.url);
    const target = url.pathname + url.search;
    if (!isSafePath(target)) {
      return {
        response: gatewayError(request, 400, "Bad Request", "unsafe path", "bad request\n"),
        lane: "refused",
        reason: null,
      };
    }
    const { headers, upgrade } = laneHeaders(
      request,
      url,
      this.clientIp ? this.clientIp(request) : null,
    );
    const method = request.method.toUpperCase();

    if (upgrade) {
      if (typeof this.origin === "string" && !onWorkers()) {
        // Only Workers' `fetch` forwards an upgrade handshake. Elsewhere
        // `fetch` refuses `connection: upgrade`, so say what is missing
        // instead of failing as a 502. A function origin can use the
        // runtime's own upgrade API; `autumn edge serve` tunnels upgrades.
        const message = "this runtime cannot forward an upgrade (WebSocket) to a URL origin";
        return {
          response: gatewayError(request, 501, "Not Implemented", message, `${message}\n`),
          lane: "origin_only",
          reason: null,
        };
      }
      return this.toOrigin(request, target, headers, "origin_only", null);
    }
    if (method !== "GET" && method !== "HEAD") {
      return this.toOrigin(request, target, headers, "fallthrough", "method_not_edge_eligible");
    }
    const pairs = allowedRequestHeaders([...headers]);
    // A non-ASCII value may be bytes the Fetch API decoded as Latin-1: it
    // cannot cross the wire as the UTF-8 the capsule expects, so only the
    // origin answers it — the gateway's rule for a non-UTF-8 value. The
    // gateway checks only the headers that go to the capsule.
    if (pairs.some(([, value]) => /[^\x00-\x7f]/.test(value))) {
      return this.toOrigin(request, target, headers, "origin_only", null);
    }

    let claims = null;
    if (this.identity) {
      try {
        claims = (await this.identity(request)) || null;
      } catch {
        return this.toOrigin(request, target, headers, "fallthrough", "missing_capability");
      }
    }

    let kv = this.kv;
    if (this.kvFor) {
      try {
        kv = (await this.kvFor(request)) ?? null;
      } catch {
        kv = null;
      }
    }
    const capsule = await this.capsule;
    const outcome = await capsule.run(
      { method, uri: target, headers: pairs, identity: claims },
      { kv, preload: this.preload },
    );
    if (outcome.kind === "served") {
      const response = intoResponse(outcome.response, method === "HEAD");
      if (response) {
        // They replace a capsule header of the same name; a name given more
        // than once keeps every value.
        const extra = await this.staticHeaders();
        for (const [name] of extra) response.headers.delete(name);
        for (const [name, value] of extra) response.headers.append(name, value);
        return { response, lane: "edge", reason: null };
      }
      return this.toOrigin(request, target, headers, "fallthrough", "capsule_error");
    }
    return this.toOrigin(request, target, headers, "fallthrough", outcome.reason);
  }

  /// Probed headers first, then `responseHeaders`, which replace a probed
  /// header of the same name.
  async staticHeaders() {
    let probed = [];
    if (this.probe) {
      probed = await this.probe;
    } else if (Date.now() >= this.probeRetryAt) {
      this.probe = probeStaticHeaders(this.origin, this.probePath, this.probeTimeoutMs).catch(
        (err) => {
          // Serve without probed headers for a while, then probe again.
          this.probe = null;
          this.probeRetryAt = Date.now() + PROBE_RETRY_MS;
          console.warn(`[autumn-edge] origin header probe failed: ${messageOf(err)}`);
          return [];
        },
      );
      probed = await this.probe;
    }
    const explicit = new Set(this.responseHeaders.map(([name]) => name));
    return [...probed.filter(([name]) => !explicit.has(name)), ...this.responseHeaders];
  }

  async toOrigin(request, target, headers, lane, reason) {
    if (typeof this.origin === "function") {
      const forwarded = new Request(request, { headers });
      return { response: await this.origin(forwarded), lane, reason };
    }
    headers.delete("host");
    const init = { method: request.method, headers, redirect: "manual" };
    if (request.body && request.method !== "GET" && request.method !== "HEAD") {
      init.body = request.body;
      init.duplex = "half";
    }
    let answer;
    try {
      answer = await fetch(this.origin + target, init);
    } catch {
      const message = "the origin did not answer";
      return {
        response: gatewayError(request, 502, "Bad Gateway", message, "bad gateway\n"),
        lane,
        reason,
      };
    }
    if (answer.status === 101) return { response: answer, lane, reason };
    const out = new Headers(answer.headers);
    const named = (out.get("connection") || "").split(",").map((t) => t.trim().toLowerCase());
    for (const name of [...HOP_BY_HOP, ...named]) if (name && name !== "host") out.delete(name);
    if (out.has("content-encoding") && !onWorkers()) {
      // `fetch` decompressed the body but kept the origin's framing headers.
      // Workers re-encodes a body to match `content-encoding`; any other
      // runtime would send plain bytes labelled as compressed.
      out.delete("content-encoding");
      out.delete("content-length");
    }
    return {
      response: new Response(answer.body, {
        status: answer.status,
        statusText: answer.statusText,
        headers: out,
      }),
      lane,
      reason,
    };
  }
}

/// Whether this is Cloudflare Workers. Two things only Workers' Fetch API
/// does: `fetch` forwards an upgrade (WebSocket) handshake, and a returned
/// `Response` re-encodes its body to match `content-encoding` (its `fetch`
/// decodes a compressed body as it is read). Node, Deno and Bun do neither.
function onWorkers() {
  return globalThis.navigator?.userAgent === "Cloudflare-Workers";
}

/// The origin's static security headers: each of `SECURITY_HEADERS` and
/// `content-security-policy` that two `GET`s return with the same values.
/// A CSP nonce changes, so it is not copied. CORS is never copied. Each
/// `GET` that has not answered within `timeoutMs` fails the probe.
export async function probeStaticHeaders(origin, path = "/", timeoutMs = PROBE_TIMEOUT_MS) {
  const get = async () => {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const answer = await fetch(origin + path, { redirect: "manual", signal: controller.signal });
      await answer.body?.cancel();
      return answer.headers;
    } finally {
      clearTimeout(timer);
    }
  };
  const first = await get();
  const second = await get();
  const out = [];
  for (const name of [...SECURITY_HEADERS, "content-security-policy"]) {
    const value = first.get(name);
    if (value !== null && value === second.get(name)) out.push([name, value]);
  }
  return out;
}

// ── the Durable Object store (ADR-0058) ──────────────────────────────
//
// A second Cloudflare substrate for `EdgeKv`: one SQLite-backed Durable
// Object per shard, usually per tenant. The origin publishes into it
// through a signed `POST`; the capsule only reads. Nothing here imports a
// vendor module: the generated `worker.mjs` wraps `EdgeStore` in a
// `DurableObject` class. `storage` is a Durable Object's `ctx.storage`, or
// any object with the same `sql.exec` and `transactionSync`.

/// The path the generated Worker answers publishes on.
export const EDGE_PUBLISH_PATH = "/__autumn/edge/publish";
/// The request headers of a publish: unix seconds, and `v1=<hex>`.
export const PUBLISH_TIMESTAMP_HEADER = "x-autumn-edge-timestamp";
export const PUBLISH_SIGNATURE_HEADER = "x-autumn-edge-signature";
/// How far a publish timestamp may be from the Worker's clock.
export const PUBLISH_MAX_SKEW_SECONDS = 300;
/// Limits of one publish.
export const PUBLISH_MAX_BODY_BYTES = 32 * 1024 * 1024;
export const PUBLISH_MAX_ENTRIES = 1000;
export const PUBLISH_MAX_KEY_BYTES = 512;
/// The largest value. Cloudflare caps a SQLite row at 8 MB, and a larger
/// value fails the whole batch in the store, where a retry cannot help.
export const PUBLISH_MAX_VALUE_BYTES = 7 * 1024 * 1024;
/// The longest shard name. Same rule as the SQLite fleet's tenant ids.
export const SHARD_MAX_BYTES = 128;

const STORE_SCHEMA =
  "CREATE TABLE IF NOT EXISTS edge_kv " +
  "(key TEXT PRIMARY KEY, value BLOB, version INTEGER NOT NULL) WITHOUT ROWID";
const STORE_READ = "SELECT value FROM edge_kv WHERE key = ?";
// An entry older than the stored one is skipped, so a late publish cannot
// undo a newer one. An equal version writes again, so a retry is harmless.
const STORE_UPSERT =
  "INSERT INTO edge_kv (key, value, version) VALUES (?, ?, ?) " +
  "ON CONFLICT(key) DO UPDATE SET value = excluded.value, version = excluded.version " +
  "WHERE excluded.version >= edge_kv.version";

/// Whether `name` is a valid shard: `[a-z0-9_-]`, at most 128 bytes, and
/// starts with a letter or a digit. The fleet's `TenantDbId` rule, without
/// the Windows device names, which a shard never becomes a file under.
export function isShardName(name) {
  return (
    typeof name === "string" &&
    name.length > 0 &&
    name.length <= SHARD_MAX_BYTES &&
    /^[a-z0-9][a-z0-9_-]*$/.test(name)
  );
}

/// The tenant shard of a request host, as `tenancy.source = "subdomain"`
/// reads it at the origin: the first label before `baseDomain`, or, with no
/// `baseDomain`, the first label of a host with three or more labels (or of
/// `<tenant>.localhost`). `null` when the host names no valid shard.
export function subdomainShard(host, baseDomain = null) {
  if (typeof host !== "string") return null;
  const name = host.split(":")[0].trim().toLowerCase();
  if (name === "" || /^[0-9.]+$/.test(name) || name.startsWith("[")) return null;
  let tenant;
  if (baseDomain) {
    const base = String(baseDomain).trim().toLowerCase();
    if (!name.endsWith("." + base)) return null;
    tenant = name.slice(0, name.length - base.length - 1).split(".")[0];
  } else {
    const labels = name.split(".").filter((label) => label !== "");
    if (labels.length < 2) return null;
    if (labels.length === 2 && labels[1] !== "localhost") return null;
    tenant = labels[0];
  }
  return isShardName(tenant) ? tenant : null;
}

/// The store inside one Durable Object.
export class EdgeStore {
  constructor(storage) {
    this.storage = storage;
    storage.sql.exec(STORE_SCHEMA);
  }

  /// The value under `key`, or `null`. A deleted key reads as `null`.
  read(key) {
    const rows = this.storage.sql.exec(STORE_READ, String(key)).toArray();
    const value = rows.length === 1 ? rows[0].value : null;
    return value === null || value === undefined ? null : value;
  }

  /// Write `entries` (`[{ key, value }]`, `value` bytes or `null` to delete)
  /// at `version`, all or nothing. Returns `{ written, stale }`.
  publish({ version, entries }) {
    if (!Number.isSafeInteger(version) || version < 0) {
      throw new TypeError("a publish version is a non-negative safe integer");
    }
    return this.storage.transactionSync(() => {
      let written = 0;
      for (const { key, value } of entries) {
        const bytes = value === null || value === undefined ? null : toBytes(value);
        const blob =
          bytes === null
            ? null
            : bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
        const cursor = this.storage.sql.exec(STORE_UPSERT, String(key), blob, version);
        cursor.toArray();
        if (cursor.rowsWritten > 0) written += 1;
      }
      return { written, stale: entries.length - written };
    });
  }
}

/// A KV source over the store of `shard` in a Durable Object namespace.
/// The object class must have a `read(key)` RPC method. A session record
/// is for the host only, so the capsule cannot read one: such a key is a
/// miss.
export function durableObjectKv(namespace, shard) {
  const stub = namespace.get(namespace.idFromName(shard));
  return (key) => (String(key).startsWith(SESSION_KEY_PREFIX) ? null : stub.read(key));
}

// ── edge identity from the store (ADR-0058) ─────────────────────────────

/// The key prefix of a session record. The rest of the key is the hex
/// SHA-256 of the session id, so the store holds no live credential.
export const SESSION_KEY_PREFIX = "session:";
/// The session cookie name that `session.cookie_name` sets by default.
export const SESSION_COOKIE_NAME = "autumn.sid";
const SESSION_ID = /^[A-Za-z0-9-]{1,128}$/;

/// The session id in the request's session cookie, or `null`. The cookie
/// is `<id>` or `<id>.<signature>`; only the id is used. A cookie that is
/// set twice is ambiguous, so it gives `null`.
export function sessionCookieId(request, cookieName = SESSION_COOKIE_NAME) {
  const header = request.headers.get("cookie");
  if (!header) return null;
  let found = null;
  for (const part of header.split(";")) {
    const eq = part.indexOf("=");
    if (eq < 0 || part.slice(0, eq).trim() !== cookieName) continue;
    if (found !== null) return null;
    found = part.slice(eq + 1).trim();
  }
  if (found === null) return null;
  const dot = found.indexOf(".");
  const id = dot < 0 ? found : found.slice(0, dot);
  return SESSION_ID.test(id) ? id : null;
}

/// The store key of a session id: `session:<hex SHA-256 of the id>`.
export async function sessionKey(id) {
  const digest = await crypto.subtle.digest("SHA-256", encoder.encode(id));
  return SESSION_KEY_PREFIX + hexOf(new Uint8Array(digest));
}

/// A session reader over the store of `shard`. Unlike `durableObjectKv`, a
/// store failure throws, so the gateway sends the request to the origin.
export function durableObjectSessions(namespace, shard) {
  const stub = namespace.get(namespace.idFromName(shard));
  return (key) => stub.read(key);
}

/// An `identity` resolver for `createEdgeGateway` (ADR-0005, ADR-0058).
///
///   cookieName   the session cookie (`session.cookie_name`)
///   sessionsFor  `(request) => (key) => bytes | null`, or `null` when the
///                request has no store
///   now          unix seconds; defaults to the clock
///
/// It gives `{ user_id, roles }` for a live record, else `null`. A record
/// is live when it parses and `expires_at` is after `now`. The capsule
/// gets only these claims: never the cookie, the id or the record.
export function sessionIdentity({
  cookieName = SESSION_COOKIE_NAME,
  sessionsFor,
  now = () => Math.floor(Date.now() / 1000),
} = {}) {
  if (typeof sessionsFor !== "function") {
    throw new TypeError("sessionIdentity needs `sessionsFor`");
  }
  return async (request) => {
    const id = sessionCookieId(request, cookieName);
    if (id === null) return null;
    const read = await sessionsFor(request);
    if (!read) return null;
    const value = await read(await sessionKey(id));
    if (value === null || value === undefined) return null;
    let record;
    try {
      record = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(toBytes(value)));
    } catch {
      return null;
    }
    const { user_id: userId, roles, expires_at: expiresAt } = record ?? {};
    if (typeof userId !== "string" || userId === "") return null;
    if (!Array.isArray(roles) || !roles.every((role) => typeof role === "string")) return null;
    if (!Number.isSafeInteger(expiresAt) || expiresAt <= now()) return null;
    return { user_id: userId, roles: [...roles] };
  };
}

function hexOf(bytes) {
  let out = "";
  for (const byte of bytes) out += byte.toString(16).padStart(2, "0");
  return out;
}

function bytesOfHex(text) {
  if (!/^(?:[0-9a-f]{2})+$/.test(text)) return null;
  const out = new Uint8Array(text.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(text.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function signedMessage(timestamp, body) {
  const head = encoder.encode(`${timestamp}.`);
  return concat([head, body], head.length + body.length);
}

async function hmacKey(secret, usage) {
  return crypto.subtle.importKey(
    "raw",
    encoder.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    [usage],
  );
}

/// The `x-autumn-edge-signature` value for `body` at `timestamp`:
/// `v1=` and the hex HMAC-SHA256 of `<timestamp>.<body>` under `secret`.
export async function signPublish(secret, timestamp, body) {
  const bytes = typeof body === "string" ? encoder.encode(body) : toBytes(body);
  const key = await hmacKey(secret, "sign");
  const mac = await crypto.subtle.sign("HMAC", key, signedMessage(timestamp, bytes));
  return `v1=${hexOf(new Uint8Array(mac))}`;
}

function publishError(status, text) {
  return { error: plain(status, text) };
}

async function readLimited(request, limit) {
  const declared = Number(request.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > limit) return null;
  if (!request.body) return new Uint8Array(0);
  const reader = request.body.getReader();
  const parts = [];
  let length = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    length += value.length;
    if (length > limit) {
      await reader.cancel();
      return null;
    }
    parts.push(value);
  }
  return concat(parts, length);
}

/// Check a publish request and parse its body. Returns `{ batch }` with
/// `{ shard, version, entries: [{ key, value }] }`, or `{ error }`, a
/// `Response`. `now` is unix seconds.
export async function verifyPublish(request, secret, now = Math.floor(Date.now() / 1000)) {
  if (request.method.toUpperCase() !== "POST") return publishError(405, "use POST\n");
  if (typeof secret !== "string" || secret === "") {
    return publishError(404, "publishing is off: set EDGE_PUBLISH_SECRET\n");
  }
  const stamp = request.headers.get(PUBLISH_TIMESTAMP_HEADER) || "";
  const timestamp = /^[0-9]{1,15}$/.test(stamp) ? Number(stamp) : NaN;
  if (!Number.isSafeInteger(timestamp) || Math.abs(now - timestamp) > PUBLISH_MAX_SKEW_SECONDS) {
    return publishError(401, "bad or stale timestamp\n");
  }
  const signature = request.headers.get(PUBLISH_SIGNATURE_HEADER) || "";
  const mac = signature.startsWith("v1=") ? bytesOfHex(signature.slice(3)) : null;
  if (!mac || mac.length !== 32) return publishError(401, "bad signature\n");
  const body = await readLimited(request, PUBLISH_MAX_BODY_BYTES);
  if (body === null) return publishError(413, "publish body is too large\n");
  const key = await hmacKey(secret, "verify");
  // `verify` compares in constant time.
  if (!(await crypto.subtle.verify("HMAC", key, mac, signedMessage(stamp, body)))) {
    return publishError(401, "bad signature\n");
  }

  let parsed;
  try {
    parsed = JSON.parse(lossy.decode(body));
  } catch {
    return publishError(400, "the body is not JSON\n");
  }
  const { shard, version, entries } = parsed ?? {};
  if (!isShardName(shard)) return publishError(400, "bad `shard`\n");
  if (!Number.isSafeInteger(version) || version < 0) return publishError(400, "bad `version`\n");
  if (!Array.isArray(entries) || entries.length > PUBLISH_MAX_ENTRIES) {
    return publishError(400, `\`entries\` is a list of at most ${PUBLISH_MAX_ENTRIES}\n`);
  }
  const out = [];
  for (const entry of entries) {
    const name = entry?.key;
    if (typeof name !== "string" || name === "" || encoder.encode(name).length > PUBLISH_MAX_KEY_BYTES) {
      return publishError(400, "bad entry `key`\n");
    }
    const raw = entry.value_b64;
    if (raw === null) {
      out.push({ key: name, value: null });
      continue;
    }
    if (typeof raw !== "string") return publishError(400, `bad \`value_b64\` for \`${name}\`\n`);
    let value;
    try {
      value = decodeBase64(raw);
    } catch {
      return publishError(400, `bad \`value_b64\` for \`${name}\`\n`);
    }
    if (value.length > PUBLISH_MAX_VALUE_BYTES) {
      return publishError(400, `the value of \`${name}\` is over ${PUBLISH_MAX_VALUE_BYTES} bytes\n`);
    }
    out.push({ key: name, value });
  }
  return { batch: { shard, version, entries: out } };
}

/// Answer a publish: verify it, then write it into its shard's object
/// through the `publish` RPC method. `namespace` is the Durable Object
/// binding. A store failure is a 503, so the publisher retries.
export async function handlePublish(request, { secret, namespace, now } = {}) {
  const { batch, error } = await verifyPublish(request, secret, now);
  if (error) return error;
  let result;
  try {
    const stub = namespace.get(namespace.idFromName(batch.shard));
    result = await stub.publish({ version: batch.version, entries: batch.entries });
  } catch (err) {
    console.warn(`[autumn-edge] publish to shard ${batch.shard} failed: ${messageOf(err)}`);
    return plain(503, "the store did not take the publish\n");
  }
  return new Response(JSON.stringify(result), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

// ── the error page ───────────────────────────────────────────────────

/// The page `autumn_ui::error_page::error_page` renders. It loads no asset:
/// the origin that has the stylesheet may be the one that is down.
function errorPage(status, reason, message) {
  return (
    '<!DOCTYPE html><html lang="en"><head><meta charset="utf-8">' +
    '<meta name="viewport" content="width=device-width, initial-scale=1">' +
    `<title>${status} ${reason}</title><style>${ERROR_PAGE_CSS}</style></head>` +
    `<body><main class="text-center"><p>${status}</p><h1>${reason}</h1><p>${message}</p>` +
    '<a href="/">Go to homepage</a></main></body></html>'
  );
}

/// A copy of `autumn_ui::error_page::ERROR_PAGE_CSS`. Do not edit it here: a
/// test in `tests/js_host.rs` compares the two and can write this copy.
const ERROR_PAGE_CSS = `/* Autumn design tokens v2 (#3396).
   Colors: light-dark(<light>, <dark>). The OS selects the scheme.
   data-theme="light|dark" overrides it on any element. */
:root {
    color-scheme: light dark;

    --bg: light-dark(#f9fafb, #0f1117);
    --surface: light-dark(#ffffff, #181b24);
    --surface-muted: light-dark(#f1f5f9, #262a38);
    --text: light-dark(#111827, #e6e8ef);
    --text-muted: light-dark(#666e7b, #a1a7b8);
    --border: light-dark(#e5e7eb, #363c50);
    /* A text input's only boundary: 3:1 on every surface (WCAG 1.4.11). */
    --control-border: light-dark(#848b98, #70778e);
    --primary: light-dark(#7c3aed, #a78bfa);
    --primary-hover: light-dark(#6d28d9, #c4b5fd);
    --primary-light: light-dark(#ede9fe, #2e1f5c);
    --on-primary: light-dark(#ffffff, #1a1033);
    --danger: light-dark(#dc2626, #f87171);
    --danger-hover: light-dark(#b91c1c, #fca5a5);
    --danger-light: light-dark(#fee2e2, #3f1518);
    --on-danger: light-dark(#ffffff, #2a0a0a);
    --success: light-dark(#059669, #34d399);
    --success-light: light-dark(#ecfdf5, #0f2e24);
    --success-text: light-dark(#065f46, #6ee7b7);
    --warning: light-dark(#d97706, #fbbf24);
    --warning-light: light-dark(#fffbeb, #33260a);
    --warning-text: light-dark(#92400e, #fcd34d);
    --info: light-dark(#1e3a8a, #93c5fd);
    --info-light: light-dark(#eff6ff, #172036);

    --shadow: 0 1px 3px light-dark(rgb(0 0 0 / 10%), rgb(0 0 0 / 50%)), 0 1px 2px light-dark(rgb(0 0 0 / 6%), rgb(0 0 0 / 30%));

    /* Type scale. */
    --font-family: system-ui, -apple-system, sans-serif;
    --font-mono: ui-monospace, SFMono-Regular, Menlo, monospace;
    --font-size-xs: 0.75rem;
    --font-size-sm: 0.875rem;
    --font-size-md: 1rem;
    --font-size-lg: 1.125rem;
    --font-size-xl: 1.25rem;
    --font-size-2xl: 1.5rem;
    --line-height-tight: 1.25;
    --line-height-normal: 1.5;
    --font-weight-normal: 400;
    --font-weight-medium: 500;
    --font-weight-semibold: 600;
    --font-weight-bold: 700;

    /* Radius scale. --radius is the default control radius. */
    --radius-sm: 0.25rem;
    --radius-md: 0.5rem;
    --radius-lg: 0.75rem;
    --radius-full: 9999px;
    --radius: var(--radius-md);

    /* Z-index scale. */
    --z-dropdown: 50;
    --z-sticky: 100;
    --z-banner: 1000;
    --z-toast: 1100;
    --z-tooltip: 1200;

    /* Breakpoints. For reference only: @media cannot read var(). */
    --breakpoint-sm: 640px;
    --breakpoint-md: 768px;
    --breakpoint-lg: 1024px;
    --breakpoint-xl: 1280px;

    --density-scale: 1;
}

/* Space scale. The [data-density] rule declares it again. Thus a subtree
   with its own density gets new values. */
:root,
[data-density] {
    --space-1: calc(0.25rem * var(--density-scale));
    --space-2: calc(0.5rem * var(--density-scale));
    --space-3: calc(0.75rem * var(--density-scale));
    --space-4: calc(1rem * var(--density-scale));
    --space-5: calc(1.25rem * var(--density-scale));
    --space-6: calc(1.5rem * var(--density-scale));
    --space-8: calc(2rem * var(--density-scale));
}

[data-density="compact"] { --density-scale: 0.75; }
[data-density="comfortable"] { --density-scale: 1; }
[data-density="spacious"] { --density-scale: 1.25; }

[data-theme="light"] { color-scheme: light; }
[data-theme="dark"] { color-scheme: dark; }

/* Browsers without light-dark(): the light values, in the light scheme. */
@supports not (color: light-dark(#000, #fff)) {
    :root {
        color-scheme: light;
        --bg: #f9fafb;
        --surface: #ffffff;
        --surface-muted: #f1f5f9;
        --text: #111827;
        --text-muted: #666e7b;
        --border: #e5e7eb;
        --control-border: #848b98;
        --primary: #7c3aed;
        --primary-hover: #6d28d9;
        --primary-light: #ede9fe;
        --on-primary: #ffffff;
        --danger: #dc2626;
        --danger-hover: #b91c1c;
        --danger-light: #fee2e2;
        --on-danger: #ffffff;
        --success: #059669;
        --success-light: #ecfdf5;
        --success-text: #065f46;
        --warning: #d97706;
        --warning-light: #fffbeb;
        --warning-text: #92400e;
        --info: #1e3a8a;
        --info-light: #eff6ff;
        --shadow: 0 1px 3px rgb(0 0 0 / 10%), 0 1px 2px rgb(0 0 0 / 6%);
    }
    [data-theme] { color-scheme: light; }
}

body {
    font-family: var(--font-family);
    margin: 0;
    min-height: 100vh;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 1rem;
    background: var(--bg);
    color: var(--text);
}
.text-center { text-align: center; }
code {
    padding: 0.125rem 0.5rem;
    border-radius: 0.25rem;
    font-size: 0.875rem;
    font-family: ui-monospace, monospace;
}
a {
    display: inline-block;
    padding: 0.5rem 1rem;
    font-size: 0.875rem;
    border-radius: 0.375rem;
    text-decoration: none;
    transition: opacity 0.15s;
}
a:hover { opacity: 0.8; }
`;
