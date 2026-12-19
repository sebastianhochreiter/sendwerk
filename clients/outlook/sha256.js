/*
 * Incremental SHA-256 for the Sendwerk Outlook add-in (plain JS, no bundler).
 *
 * WebCrypto can only digest a complete buffer, but the add-in uploads chunks
 * of a file as Blobs and needs a per-file digest over all bytes in order, so
 * this class keeps the state between update() calls. Loaded as a classic
 * <script> it defines the global Sha256; under Node it exports the class.
 */
(function (root, factory) {
  "use strict";
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.Sha256 = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  var K = new Uint32Array([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
  ]);

  var IV = new Uint32Array([
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19
  ]);

  function Sha256() {
    this.h = new Uint32Array(IV);
    this.w = new Uint32Array(64);
    this.block = new Uint8Array(64);
    this.blockLen = 0;
    this.total = 0; // bytes fed in, exact as a JS number up to 2^53
    this.result = null; // hex string once finished
  }

  Sha256.prototype._compress = function (p, off) {
    var w = this.w;
    var i, x, y, s0, s1;
    for (i = 0; i < 16; i++) {
      var j = off + i * 4;
      w[i] = ((p[j] << 24) | (p[j + 1] << 16) | (p[j + 2] << 8) | p[j + 3]) | 0;
    }
    for (i = 16; i < 64; i++) {
      x = w[i - 15];
      y = w[i - 2];
      s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
      s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) | 0;
    }
    var a = this.h[0], b = this.h[1], c = this.h[2], d = this.h[3];
    var e = this.h[4], f = this.h[5], g = this.h[6], h = this.h[7];
    for (i = 0; i < 64; i++) {
      var S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      var ch = (e & f) ^ (~e & g);
      var t1 = (h + S1 + ch + K[i] + w[i]) | 0;
      var S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      var maj = (a & b) ^ (a & c) ^ (b & c);
      var t2 = (S0 + maj) | 0;
      h = g;
      g = f;
      f = e;
      e = (d + t1) | 0;
      d = c;
      c = b;
      b = a;
      a = (t1 + t2) | 0;
    }
    this.h[0] = (this.h[0] + a) | 0;
    this.h[1] = (this.h[1] + b) | 0;
    this.h[2] = (this.h[2] + c) | 0;
    this.h[3] = (this.h[3] + d) | 0;
    this.h[4] = (this.h[4] + e) | 0;
    this.h[5] = (this.h[5] + f) | 0;
    this.h[6] = (this.h[6] + g) | 0;
    this.h[7] = (this.h[7] + h) | 0;
  };

  /** update(data): feeds a Uint8Array (or ArrayBuffer) and returns this. */
  Sha256.prototype.update = function (data) {
    if (this.result !== null) throw new Error("SHA-256 state is already final");
    if (data instanceof ArrayBuffer) data = new Uint8Array(data);
    if (!data || typeof data.length !== "number") throw new TypeError("update needs bytes");
    var len = data.length;
    var i = 0;
    this.total += len;
    if (this.blockLen > 0) {
      var take = Math.min(64 - this.blockLen, len);
      this.block.set(data.subarray(0, take), this.blockLen);
      this.blockLen += take;
      i += take;
      if (this.blockLen === 64) {
        this._compress(this.block, 0);
        this.blockLen = 0;
      }
    }
    while (i + 64 <= len) {
      this._compress(data, i);
      i += 64;
    }
    if (i < len) {
      this.block.set(data.subarray(i), 0);
      this.blockLen = len - i;
    }
    return this;
  };

  Sha256.prototype._finish = function () {
    if (this.result !== null) return;
    var i;
    this.block[this.blockLen++] = 0x80;
    if (this.blockLen > 56) {
      while (this.blockLen < 64) this.block[this.blockLen++] = 0;
      this._compress(this.block, 0);
      this.blockLen = 0;
    }
    while (this.blockLen < 56) this.block[this.blockLen++] = 0;
    // Total length in bits, 64-bit big endian, split without losing precision.
    var hi = Math.floor(this.total / 0x20000000) >>> 0;
    var lo = ((this.total % 0x20000000) * 8) >>> 0;
    this.block[56] = (hi >>> 24) & 0xff;
    this.block[57] = (hi >>> 16) & 0xff;
    this.block[58] = (hi >>> 8) & 0xff;
    this.block[59] = hi & 0xff;
    this.block[60] = (lo >>> 24) & 0xff;
    this.block[61] = (lo >>> 16) & 0xff;
    this.block[62] = (lo >>> 8) & 0xff;
    this.block[63] = lo & 0xff;
    this._compress(this.block, 0);
    var hex = "";
    for (i = 0; i < 8; i++) {
      var word = this.h[i] >>> 0;
      hex += ("00000000" + word.toString(16)).slice(-8);
    }
    this.result = hex;
  };

  /** digest(): lowercase hex SHA-256 of everything fed in so far. */
  Sha256.prototype.hex = function () {
    this._finish();
    return this.result;
  };

  return Sha256;
});
