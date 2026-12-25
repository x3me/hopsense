// The proof that the model compiled to WebAssembly answers the spec's golden
// vectors. Every vector file whose function the module lists in
// `call("functions")` runs through the module's one JSON entry point and is
// compared the way core/tests/vectors.rs compares (spec/README.md). The ABI
// itself is proven here too: zero lengths, bad UTF-8 and bad JSON answer
// errors rather than trap, and `dealloc` frees what `call` returned.
//
//   node wasm/tests/vectors.mjs [path/to/the.wasm]
//
// The default path is wasm/dist/hopsense_model.wasm. No dependencies. Exits 1
// on any mismatch, any error answer, a listed function no vector file
// covers, or a check-vectors file whose function the module does not list.

import { readFile, readdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const probe = fileURLToPath(new URL('../../', import.meta.url));
const spec = join(probe, 'spec');
const wasmPath = process.argv[2] ?? join(probe, 'wasm/dist/hopsense_model.wasm');

let bytes;
try {
  bytes = await readFile(wasmPath);
} catch (e) {
  console.error(`${wasmPath}: ${e.code ?? e.message}; build the module first`);
  process.exit(1);
}
const { instance } = await WebAssembly.instantiate(bytes, {});
const { memory, alloc, dealloc, call: rawCall } = instance.exports;

// A view is made after every alloc and call, never kept: either can grow
// the memory, which detaches the buffer under an old view.
function put(data) {
  const ptr = alloc(data.length) >>> 0; // an i32 to JavaScript; a u32 here
  new Uint8Array(memory.buffer, ptr, data.length).set(data);
  return ptr;
}

const utf8 = new TextEncoder();
const fromUtf8 = new TextDecoder('utf-8', { fatal: true });

/** The answer to raw name and input bytes, as text. */
function callBytes(name, input) {
  const namePtr = put(name);
  const inPtr = put(input);
  const packed = BigInt.asUintN(64, rawCall(namePtr, name.length, inPtr, input.length));
  const outPtr = Number(packed >> 32n);
  const outLen = Number(packed & 0xffffffffn);
  const text = fromUtf8.decode(new Uint8Array(memory.buffer, outPtr, outLen));
  dealloc(namePtr, name.length);
  dealloc(inPtr, input.length);
  dealloc(outPtr, outLen);
  return text;
}

function call(name, input) {
  return JSON.parse(callBytes(utf8.encode(name), utf8.encode(JSON.stringify(input))));
}

const isError = (v) =>
  v !== null && typeof v === 'object' && !Array.isArray(v) && Object.hasOwn(v, 'error');

function kind(v) {
  if (v === null) return 'null';
  if (Array.isArray(v)) return 'array';
  return typeof v;
}

/** Why `got` is not `exp`, or null when it is. */
function compare(exp, got, tol, path) {
  const [ke, kg] = [kind(exp), kind(got)];
  const differ = () => `${path || '.'}: expected ${JSON.stringify(exp)}, got ${JSON.stringify(got)}`;
  if (ke !== kg) return differ();
  switch (ke) {
    case 'null':
      return null;
    case 'number':
      return Math.abs(exp - got) <= tol ? null : differ();
    case 'array':
      if (exp.length !== got.length) {
        return `${path || '.'}: expected ${exp.length} elements, got ${got.length}`;
      }
      for (let i = 0; i < exp.length; i++) {
        const why = compare(exp[i], got[i], tol, `${path}[${i}]`);
        if (why) return why;
      }
      return null;
    case 'object':
      for (const k of new Set([...Object.keys(exp), ...Object.keys(got)])) {
        if (!Object.hasOwn(got, k)) return `${path}.${k}: missing in the module's answer`;
        if (!Object.hasOwn(exp, k)) return `${path}.${k}: extra key in the module's answer`;
        const why = compare(exp[k], got[k], tol, `${path}.${k}`);
        if (why) return why;
      }
      return null;
    default:
      return exp === got ? null : differ();
  }
}

// The reference passes its tuples through unchanged, so a two-element sample
// stays two elements in `series.split_by_load`'s expected value; the model
// always writes the load flag. Same meaning (idle), the same normalisation as
// vectors.rs.
function normaliseSamples(v) {
  if (!Array.isArray(v)) return;
  if (v.length === 2 && typeof v[0] === 'number' && (typeof v[1] === 'number' || v[1] === null)) {
    v.push(false);
    return;
  }
  v.forEach(normaliseSamples);
}

const problems = [];

/** Runs `check`, which answers why it failed or null; a trap is a failure. */
function holds(what, check) {
  let why;
  try {
    why = check();
  } catch (e) {
    why = `trapped: ${e.message}`;
  }
  if (why) problems.push(`${what}: ${why}`);
  return !why;
}

// The ABI: every input answers, none traps, and what is returned is freed.
const errorAnswer = (name, input) => () => {
  const answer = JSON.parse(callBytes(name, input));
  return isError(answer) && typeof answer.error === 'string'
    ? null
    : `expected an error answer, got ${JSON.stringify(answer)}`;
};
const abi = [
  ['zero-length name and input', errorAnswer(new Uint8Array(0), new Uint8Array(0))],
  ['a name that is not UTF-8', errorAnswer(new Uint8Array([0xff, 0xfe]), utf8.encode('{}'))],
  ['an input that is not JSON', errorAnswer(utf8.encode('score.band'), utf8.encode('{"score": '))],
  ['an unknown name', errorAnswer(utf8.encode('score.nope'), utf8.encode('{}'))],
  ['a missing key', errorAnswer(utf8.encode('score.band'), utf8.encode('{}'))],
  ['a zero-length buffer', () => (dealloc(alloc(0) >>> 0, 0), null)],
  ['dealloc frees', () => {
    call('score.band', { score: 50 });
    const before = memory.buffer.byteLength;
    for (let i = 0; i < 20000; i++) call('score.band', { score: i % 100 });
    const after = memory.buffer.byteLength;
    return after === before ? null : `memory grew from ${before} to ${after} bytes over 20000 calls`;
  }],
];
const abiPassed = abi.filter(([what, check]) => holds(`abi / ${what}`, check)).length;
console.log(`abi: ${abiPassed}/${abi.length}`);

// The vectors.
const listed = call('functions', {});
if (!Array.isArray(listed) || !listed.every((n) => typeof n === 'string')) {
  console.error(`functions: expected a list of names, got ${JSON.stringify(listed)}`);
  process.exit(1);
}
const supported = new Set(listed);
// Only vectors/ holds functions the module is not meant to answer (the
// stateful machines, the store). Nothing but this harness runs
// check-vectors/, so a file there the module does not list is a failure,
// never a skip: a missing table entry or a mistyped "function" would
// otherwise leave its cases unchecked.
const files = [];
for (const [dir, mayBeSkipped] of [['vectors', true], ['check-vectors', false]]) {
  let names;
  try {
    names = await readdir(join(spec, dir));
  } catch (e) {
    if (e.code === 'ENOENT') continue; // check-vectors arrive with the check
    throw e;
  }
  for (const n of names.filter((n) => n.endsWith('.json')).sort()) {
    files.push({ file: join(dir, n), mayBeSkipped });
  }
}

const covered = new Set();
const skipped = [];
let cases = 0;
for (const { file, mayBeSkipped } of files) {
  const doc = JSON.parse(await readFile(join(spec, file), 'utf8'));
  const fn = doc.function;
  if (!supported.has(fn)) {
    if (mayBeSkipped) skipped.push(file);
    else problems.push(`${file}: the module does not list ${fn}`);
    continue;
  }
  covered.add(fn);
  const tol = doc.tolerance ?? 0;
  let passed = 0;
  for (const c of doc.cases) {
    cases++;
    const ok = holds(`${fn} / ${c.name}`, () => {
      if (!Object.hasOwn(c, 'input')) return 'no input (a stateful case)';
      const got = call(fn, c.input);
      if (isError(got)) return `error answer ${JSON.stringify(got.error)}`;
      const expected = structuredClone(c.expected);
      if (fn === 'series.split_by_load') normaliseSamples(expected);
      return compare(expected, got, tol, '');
    });
    if (ok) passed++;
  }
  console.log(`${fn}: ${passed}/${doc.cases.length}`);
}
for (const fn of supported) {
  if (!covered.has(fn)) problems.push(`${fn}: listed by the module, but no vector file covers it`);
}
console.log(`skipped (functions the module does not list): ${skipped.join(', ') || 'none'}`);

const version = call('spec.version', {});
const want = JSON.parse(await readFile(join(spec, 'behavior-spec.json'), 'utf8')).spec_version;
if (version !== want) {
  problems.push(`spec.version: expected ${JSON.stringify(want)}, got ${JSON.stringify(version)}`);
}
console.log(`spec.version: ${JSON.stringify(version)}`);

for (const p of problems) console.log(`FAIL ${p}`);
console.log(`${covered.size} functions, ${cases} cases, failures: ${problems.length}`);
process.exit(problems.length ? 1 : 0);
