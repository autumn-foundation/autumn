// A tiny wasm assembler for the JS host tests: capsules built byte by
// byte, so the tests need no wasm toolchain. Not a test file itself.

const uleb = (value) => {
  const out = [];
  do {
    let byte = value & 0x7f;
    value >>>= 7;
    if (value !== 0) byte |= 0x80;
    out.push(byte);
  } while (value !== 0);
  return out;
};

const sleb = (value) => {
  const out = [];
  for (;;) {
    const byte = value & 0x7f;
    value >>= 7;
    if ((value === 0 && (byte & 0x40) === 0) || (value === -1 && (byte & 0x40) !== 0)) {
      out.push(byte);
      return out;
    }
    out.push(byte | 0x80);
  }
};

const name = (text) => {
  const bytes = [...new TextEncoder().encode(text)];
  return [...uleb(bytes.length), ...bytes];
};

const section = (id, body) => [id, ...uleb(body.length), ...body];
const vector = (items) => [...uleb(items.length), ...items.flat()];

/// A capsule that writes each of `lines` to stdout, in order, then returns
/// (or traps, with `trap`). It imports only `fd_write`.
export function respond(lines, { trap = false } = {}) {
  const encoder = new TextEncoder();
  const DATA = 1024;
  const segments = [];
  const code = [];
  let at = DATA;
  for (const line of lines) {
    const bytes = [...encoder.encode(line)];
    segments.push([0x00, 0x41, ...sleb(at), 0x0b, ...uleb(bytes.length), ...bytes]);
    code.push(
      0x41, 0x00, 0x41, ...sleb(at), 0x36, 0x02, 0x00, // iovec.ptr = at
      0x41, 0x04, 0x41, ...sleb(bytes.length), 0x36, 0x02, 0x00, // iovec.len
      0x41, 0x01, 0x41, 0x00, 0x41, 0x01, 0x41, 0x08, 0x10, 0x00, 0x1a, // fd_write; drop
    );
    at += bytes.length + 8;
  }
  if (trap) code.push(0x00);
  code.push(0x0b);
  const body = [0x00, ...code]; // no locals
  const bytes = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...section(1, vector([
      [0x60, 0x04, 0x7f, 0x7f, 0x7f, 0x7f, 0x01, 0x7f],
      [0x60, 0x00, 0x00],
    ])),
    ...section(2, vector([[...name("wasi_snapshot_preview1"), ...name("fd_write"), 0x00, 0x00]])),
    ...section(3, vector([[0x01]])),
    ...section(5, vector([[0x00, ...uleb(Math.ceil((at + 1) / 65536))]])),
    ...section(7, vector([
      [...name("memory"), 0x02, 0x00],
      [...name("_start"), 0x00, 0x01],
    ])),
    ...section(10, vector([[...uleb(body.length), ...body]])),
    ...section(11, vector(segments)),
  ];
  return new WebAssembly.Module(new Uint8Array(bytes));
}

