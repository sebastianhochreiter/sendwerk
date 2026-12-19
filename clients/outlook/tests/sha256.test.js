#!/usr/bin/env node
/*
 * Checks sha256.js against Node's crypto: known vectors, block boundaries and
 * split updates (the add-in hashes a file chunk by chunk).
 * Usage: node tests/sha256.test.js
 */
"use strict";
const assert = require("assert");
const crypto = require("crypto");
const Sha256 = require("../sha256.js");

function want(buf) {
  return crypto.createHash("sha256").update(buf).digest("hex");
}
function check(buf, splits) {
  const hasher = new Sha256();
  let offset = 0;
  for (const n of splits) {
    hasher.update(buf.subarray(offset, offset + n));
    offset += n;
  }
  hasher.update(buf.subarray(offset));
  assert.strictEqual(hasher.hex(), want(buf), `mismatch for ${buf.length} bytes, splits ${splits}`);
}

// FIPS 180-4 vectors.
check(Buffer.alloc(0), []);
assert.strictEqual(new Sha256().update(Buffer.from("abc")).hex(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
assert.strictEqual(new Sha256().update(Buffer.from("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")).hex(),
  "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");

// Block boundaries: 55/56/57 and 63/64/65 bytes need different padding paths.
for (const n of [1, 55, 56, 57, 63, 64, 65, 119, 120, 127, 128, 129, 1000, 65537]) {
  const buf = crypto.randomBytes(n);
  check(buf, []);
  check(buf, [1]);
  check(buf, [17, 64, 1, 31]);
}

// Random data, random splits, 3 MiB file in 64 KiB chunks.
for (let i = 0; i < 40; i++) check(crypto.randomBytes(Math.floor(Math.random() * 5000)), [3, 7, 13, 64, 65]);
check(crypto.randomBytes(3 * 1024 * 1024 + 17), [65536, 65536]);

// Byte-by-byte update, and empty update.
const bytewise = new Sha256();
const sample = crypto.randomBytes(200);
for (const byte of sample) bytewise.update(new Uint8Array([byte]));
assert.strictEqual(bytewise.hex(), want(sample));
const withEmpty = new Sha256();
withEmpty.update(new Uint8Array(0));
withEmpty.update(Buffer.from("abc"));
assert.strictEqual(withEmpty.hex(), want(Buffer.from("abc")));

// Final state is frozen.
assert.throws(() => bytewise.update(Buffer.from("x")), /final/);

console.log("sha256.js: all vectors, boundaries, split updates and 3 MiB chunked feed match node crypto");
