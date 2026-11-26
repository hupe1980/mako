// The validator's module and the helpers both pages share: the Validator
// (validator.js) and the landing page's trace (trace.js). Every value reaches
// the page as text — `el` builds no markup from a string.

/** The most a message may be: a market message, not an archive. */
export const MAX = 2 * 1024 * 1024;

/** `el("div", {class: "x"}, "text", child)` — every string becomes a text node. */
export function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === false || v == null) continue;
    if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else node.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) {
    if (c == null || c === false) continue;
    node.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return node;
}

/** Load mako.wasm from `url`; resolves to `call(request) → answer`, or null without WebAssembly. */
export async function load(url) {
  if (typeof WebAssembly !== "object") return null;
  const module = await WebAssembly.compileStreaming(fetch(url)).catch(async () =>
    WebAssembly.compile(await (await fetch(url)).arrayBuffer()),
  );
  // `time-tz` links wasm-bindgen intrinsics for a system time zone the module
  // never asks for; each import fails loudly if it is ever called.
  const imports = {};
  for (const { module: m, name } of WebAssembly.Module.imports(module)) {
    (imports[m] ??= {})[name] = () => {
      throw new Error(`mako.wasm called ${m}.${name}`);
    };
  }
  const { exports: x } = await WebAssembly.instantiate(module, imports);
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  return (request) => {
    const input = enc.encode(JSON.stringify(request));
    const ptr = x.mw_alloc(input.length);
    new Uint8Array(x.memory.buffer, ptr, input.length).set(input);
    const packed = x.mw_call(ptr, input.length);
    x.mw_free(ptr, input.length);
    const outPtr = Number(packed >> 32n);
    const outLen = Number(packed & 0xffffffffn);
    const out = dec.decode(new Uint8Array(x.memory.buffer, outPtr, outLen));
    x.mw_free(outPtr, outLen);
    return JSON.parse(out);
  };
}

export class MessageTooLarge extends Error {}

// UTF-8 uses at least one byte per UTF-16 code unit, including surrogate pairs.
export function fitsMessage(text) {
  return text.length <= MAX && new Blob([text]).size <= MAX;
}

export async function boundedBytes(stream) {
  const reader = stream.getReader();
  const parts = [];
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > MAX) {
        await reader.cancel().catch(() => {});
        throw new MessageTooLarge();
      }
      parts.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  return new Uint8Array(await new Blob(parts).arrayBuffer());
}

/** Read UTF-8 or ISO 8859-1 (UNOC); gzip is identified by its header. */
export async function readFile(file) {
  if (file.size > MAX * 4) throw new MessageTooLarge();
  const header = new Uint8Array(await file.slice(0, 2).arrayBuffer());
  const gzip = header[0] === 0x1f && header[1] === 0x8b;
  if (!gzip && file.size > MAX) throw new MessageTooLarge();
  const stream = file.stream();
  const bytes = await boundedBytes(gzip ? stream.pipeThrough(new DecompressionStream("gzip")) : stream);
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    // Each non-ASCII Latin-1 byte needs two bytes when sent to the validator.
    let size = bytes.length;
    for (const byte of bytes) {
      if (byte >= 128 && ++size > MAX) throw new MessageTooLarge();
    }
    let text = "";
    for (let i = 0; i < bytes.length; i += 8192) {
      text += String.fromCharCode(...bytes.subarray(i, i + 8192));
    }
    return text;
  }
}

/** On a narrow screen the tab row scrolls; bring the current tab into view. */
export function showCurrentTab() {
  const row = document.querySelector(".vt-tabs");
  const tab = row?.querySelector('[aria-current="page"]');
  if (tab && row.scrollWidth > row.clientWidth) {
    row.scrollLeft = tab.offsetLeft - (row.clientWidth - tab.offsetWidth) / 2;
  }
}
