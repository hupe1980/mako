import assert from "node:assert/strict";
import test from "node:test";
import { gzipSync } from "node:zlib";
import { MAX, MessageTooLarge, boundedBytes, fitsMessage, readFile } from "../static/validator/module.js";

test("plain and gzip files use the decoded UTF-8 byte boundary", async () => {
  for (const encode of [bytes => bytes, gzipSync]) {
    for (const length of [MAX - 1, MAX, MAX + 1]) {
      const file = new Blob([encode(Buffer.alloc(length, 32))]);
      if (length > MAX) await assert.rejects(readFile(file), MessageTooLarge);
      else assert.equal((await readFile(file)).length, length);
    }
  }
  const unicode = "ä".repeat(MAX / 2);
  assert.ok(fitsMessage(unicode));
  assert.ok(!fitsMessage(unicode + "a"));
  assert.equal(await readFile(new Blob([Buffer.alloc(MAX / 2, 0xe4)])), unicode);
  await assert.rejects(readFile(new Blob([Buffer.alloc(MAX / 2 + 1, 0xe4)])), MessageTooLarge);
  await assert.rejects(readFile(new Blob([Uint8Array.of(0x1f, 0x8b)])));
});

test("overflow cancels the producer on the first excess chunk and releases the reader", async () => {
  let pulls = 0;
  let cancelled = false;
  const stream = new ReadableStream({
    pull(controller) {
      pulls++;
      controller.enqueue(new Uint8Array(pulls === 1 ? MAX : 1));
    },
    cancel() { cancelled = true; },
  }, { highWaterMark: 0 });
  await assert.rejects(boundedBytes(stream), MessageTooLarge);
  assert.equal(pulls, 2);
  assert.ok(cancelled);
  assert.ok(!stream.locked);
});
