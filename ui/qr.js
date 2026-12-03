/* QR codes for pairing a phone: byte mode, error correction level M, versions 1-6 (up to 106 bytes), with the mask
   chosen by the standard penalty rules. qrMatrix(text) gives the modules; qrSvg(text) draws them dark on white with a
   quiet zone. Nothing is stored or logged. */
(function (root) {
  const EXP = new Array(512), LOG = new Array(256);
  for (let i = 0, x = 1; i < 255; i++, x = (x << 1) ^ (x & 0x80 ? 0x11d : 0)) (EXP[i] = x), (LOG[x] = i);
  for (let i = 255; i < 512; i++) EXP[i] = EXP[i - 255];
  const mul = (a, b) => (a && b ? EXP[LOG[a] + LOG[b]] : 0);

  /** Reed-Solomon error correction codewords for `data` (n of them). */
  function rsEcc(data, n) {
    let g = [1];
    for (let i = 0; i < n; i++) {
      const next = new Array(g.length + 1).fill(0);
      g.forEach((c, j) => ((next[j] ^= c), (next[j + 1] ^= mul(c, EXP[i]))));
      g = next;
    }
    const r = new Array(n).fill(0);
    for (const d of data) {
      const f = d ^ r.shift();
      r.push(0);
      for (let j = 0; j < n; j++) r[j] ^= mul(g[j + 1], f);
    }
    return r;
  }

  // Level M, per version: [all codewords, error correction codewords per block, blocks] (every block the same size).
  const LEVEL_M = [null, [26, 10, 1], [44, 16, 1], [70, 26, 1], [100, 18, 2], [134, 24, 2], [172, 16, 4]];
  const ALIGN = [null, 0, 18, 22, 26, 30, 34];
  const MASKS = [
    (r, c) => (r + c) % 2 === 0,
    (r) => r % 2 === 0,
    (r, c) => c % 3 === 0,
    (r, c) => (r + c) % 3 === 0,
    (r, c) => (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0,
    (r, c) => ((r * c) % 2) + ((r * c) % 3) === 0,
    (r, c) => (((r * c) % 2) + ((r * c) % 3)) % 2 === 0,
    (r, c) => (((r + c) % 2) + ((r * c) % 3)) % 2 === 0,
  ];

  /** The 15 format bits for level M and `mask` (BCH code, then the standard XOR). */
  function formatBits(mask) {
    const data = (0 << 3) | mask; // level M is 00
    let rem = data;
    for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >> 9) & 1 ? 0x537 : 0);
    return ((data << 10) | rem) ^ 0x5412;
  }

  /** The codewords for `bytes` at `version`: data with mode, length and padding, then error correction, interleaved. */
  function codewords(bytes, version) {
    const [total, ecc, blocks] = LEVEL_M[version];
    const dataLen = total - ecc * blocks;
    const bits = [];
    const put = (v, n) => { for (let i = n - 1; i >= 0; i--) bits.push((v >> i) & 1); };
    put(4, 4); // byte mode
    put(bytes.length, 8);
    bytes.forEach((b) => put(b, 8));
    put(0, Math.min(4, dataLen * 8 - bits.length));
    while (bits.length % 8) bits.push(0);
    const data = [];
    for (let i = 0; i < bits.length; i += 8) data.push(bits.slice(i, i + 8).reduce((a, b) => (a << 1) | b, 0));
    for (let pad = 0xec; data.length < dataLen; pad ^= 0xec ^ 0x11) data.push(pad);
    const per = dataLen / blocks, split = [];
    for (let b = 0; b < blocks; b++) split.push(data.slice(b * per, (b + 1) * per));
    const ecs = split.map((d) => rsEcc(d, ecc));
    const out = [];
    for (let i = 0; i < per; i++) split.forEach((d) => out.push(d[i]));
    for (let i = 0; i < ecc; i++) ecs.forEach((e) => out.push(e[i]));
    return out;
  }

  /** The function patterns (finders, timing, alignment, format areas) and which modules they take. */
  function base(version) {
    const size = 17 + 4 * version;
    const m = Array.from({ length: size }, () => new Array(size).fill(false));
    const fixed = Array.from({ length: size }, () => new Array(size).fill(false));
    const set = (r, c, dark) => { m[r][c] = dark; fixed[r][c] = true; };
    for (let i = 0; i < size; i++) (set(6, i, i % 2 === 0), set(i, 6, i % 2 === 0));
    for (const [r0, c0] of [[0, 0], [0, size - 7], [size - 7, 0]]) {
      for (let r = -1; r <= 7; r++) for (let c = -1; c <= 7; c++) {
        const rr = r0 + r, cc = c0 + c;
        if (rr < 0 || cc < 0 || rr >= size || cc >= size) continue;
        const ring = Math.max(Math.abs(r - 3), Math.abs(c - 3));
        set(rr, cc, ring !== 2 && ring !== 4);
      }
    }
    if (ALIGN[version]) {
      const a = ALIGN[version];
      for (let r = -2; r <= 2; r++) for (let c = -2; c <= 2; c++) set(a + r, a + c, Math.max(Math.abs(r), Math.abs(c)) !== 1);
    }
    for (let i = 0; i < 9; i++) (fixed[8][i] = true), (fixed[i][8] = true);
    for (let i = 0; i < 8; i++) (fixed[8][size - 1 - i] = true), (fixed[size - 1 - i][8] = true);
    set(size - 8, 8, true); // the dark module
    return { size, m, fixed };
  }

  function drawFormat(m, size, mask) {
    const f = formatBits(mask), bit = (i) => ((f >> i) & 1) === 1;
    for (let i = 0; i <= 5; i++) m[i][8] = bit(i);
    m[7][8] = bit(6);
    m[8][8] = bit(7);
    m[8][7] = bit(8);
    for (let i = 9; i < 15; i++) m[8][14 - i] = bit(i);
    for (let i = 0; i < 8; i++) m[8][size - 1 - i] = bit(i);
    for (let i = 8; i < 15; i++) m[size - 15 + i][8] = bit(i);
    m[size - 8][8] = true;
  }

  /** Standard penalty: runs of five or more, 2x2 blocks, finder-like patterns, and dark/light balance. */
  function penalty(m) {
    const n = m.length;
    let p = 0;
    const lines = [];
    for (let i = 0; i < n; i++) (lines.push(m[i]), lines.push(m.map((row) => row[i])));
    const finder = [true, false, true, true, true, false, true];
    for (const line of lines) {
      for (let i = 0, run = 1; i < n; i++, run++) {
        if (i === n - 1 || line[i] !== line[i + 1]) {
          if (run >= 5) p += 3 + run - 5;
          run = 0;
        }
      }
      for (let i = 0; i + 7 <= n; i++) {
        if (!finder.every((v, k) => line[i + k] === v)) continue;
        const light = (a, b) => { for (let k = a; k < b; k++) if (k >= 0 && k < n && line[k]) return false; return true; };
        if (light(i - 4, i) || light(i + 7, i + 11)) p += 40;
      }
    }
    for (let r = 0; r + 1 < n; r++) for (let c = 0; c + 1 < n; c++) {
      const v = m[r][c];
      if (m[r][c + 1] === v && m[r + 1][c] === v && m[r + 1][c + 1] === v) p += 3;
    }
    const dark = m.reduce((a, row) => a + row.filter(Boolean).length, 0);
    p += 10 * (Math.ceil(Math.abs(dark * 20 - n * n * 10) / (n * n)) - 1);
    return p;
  }

  /** The QR code for `text`: {version, mask, size, modules (rows of booleans, true = dark)}. `mask` forces one. */
  function qrMatrix(text, opts = {}) {
    const bytes = Array.from(new TextEncoder().encode(String(text)));
    let version = 1;
    while (version <= 6 && (LEVEL_M[version][0] - LEVEL_M[version][1] * LEVEL_M[version][2]) * 8 < 12 + bytes.length * 8) version++;
    if (version > 6) throw new Error('too long for a pairing QR code');
    const words = codewords(bytes, version);
    const { size, m, fixed } = base(version);
    let k = 0;
    for (let right = size - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5;
      const up = ((size - 1 - right) >> 1) % 2 === 0;
      for (let v = 0; v < size; v++) {
        const r = up ? size - 1 - v : v;
        for (const c of [right, right - 1]) {
          if (fixed[r][c]) continue;
          m[r][c] = k < words.length * 8 ? ((words[k >> 3] >> (7 - (k & 7))) & 1) === 1 : false;
          k++;
        }
      }
    }
    const masked = (mask) => {
      const out = m.map((row, r) => row.map((v, c) => (fixed[r][c] ? v : v !== MASKS[mask](r, c))));
      drawFormat(out, size, mask);
      return out;
    };
    let best = null;
    for (const mask of opts.mask != null ? [opts.mask] : [0, 1, 2, 3, 4, 5, 6, 7]) {
      const modules = masked(mask), score = penalty(modules);
      if (!best || score < best.score) best = { version, mask, size, modules, score };
    }
    return best;
  }

  /** An SVG of the QR code, `px` wide, dark on white with a four-module quiet zone. */
  function qrSvg(text, px = 200) {
    const q = qrMatrix(text), w = q.size + 8;
    let d = '';
    q.modules.forEach((row, r) => row.forEach((dark, c) => dark && (d += `M${c + 4} ${r + 4}h1v1h-1z`)));
    return `<svg xmlns="http://www.w3.org/2000/svg" width="${px}" height="${px}" viewBox="0 0 ${w} ${w}" shape-rendering="crispEdges" role="img" aria-label="QR code for pairing your phone"><rect width="${w}" height="${w}" fill="#fff"/><path d="${d}" fill="#000"/></svg>`;
  }

  Object.assign(root, { qrMatrix, qrSvg, qrInternals: { rsEcc, formatBits } });
})(typeof window !== 'undefined' ? window : globalThis);
