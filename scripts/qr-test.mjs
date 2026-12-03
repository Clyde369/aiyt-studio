// Tests ui/qr.js (the pairing QR encoder) with no dependencies: `node scripts/qr-test.mjs`. Exits 1 on any failure.
// Reference matrices were made once with libqrencode (`qrencode -8 -l M -m 0`) and are kept here as fixed vectors.
import fs from 'fs';
import vm from 'vm';
import { fileURLToPath } from 'url';

const here = fileURLToPath(new URL('.', import.meta.url));
vm.runInThisContext(fs.readFileSync(`${here}../ui/qr.js`, 'utf8'));
const { qrMatrix, qrSvg, qrInternals } = globalThis;
let failed = 0;
const check = (what, ok) => {
  if (!ok) failed++;
  console.log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
};
const eq = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// Reed-Solomon: the published "HELLO WORLD" 1-M example (data codewords -> its 10 error correction codewords).
check('Reed-Solomon matches the known 1-M vector', eq(qrInternals.rsEcc([32, 91, 11, 120, 209, 114, 220, 77, 67, 64, 236, 17, 236, 17, 236, 17], 10), [196, 35, 39, 119, 235, 215, 231, 226, 93, 23]));
// Format bits for level M, masks 0-7, from the standard's table.
const FORMAT_M = ['101010000010010', '101000100100101', '101111001111100', '101101101001011', '100010111111001', '100000011001110', '100111110010111', '100101010100000'];
check('format bits match the table for level M', FORMAT_M.every((b, mask) => qrInternals.formatBits(mask).toString(2).padStart(15, '0') === b));

// A tiny decoder written apart from the encoder: format, unmask, read in zigzag order, de-interleave, check the error
// correction, read byte mode.
const LEVEL_M = { 1: [26, 10, 1], 2: [44, 16, 1], 3: [70, 26, 1], 4: [100, 18, 2], 5: [134, 24, 2], 6: [172, 16, 4] };
const ALIGN = { 1: 0, 2: 18, 3: 22, 4: 26, 5: 30, 6: 34 };
function decode(m) {
  const n = m.length, version = (n - 17) / 4;
  let f = 0;
  for (const [r, c] of [[8, 0], [8, 1], [8, 2], [8, 3], [8, 4], [8, 5], [8, 7], [8, 8], [7, 8], [5, 8], [4, 8], [3, 8], [2, 8], [1, 8], [0, 8]]) f = (f << 1) | (m[r][c] ? 1 : 0);
  f ^= 0x5412;
  if (f >> 13 !== 0) throw new Error('not level M');
  const mask = (f >> 10) & 7;
  const fn = (r, c) => (r < 9 && c < 9) || (r < 9 && c >= n - 8) || (r >= n - 8 && c < 9) || r === 6 || c === 6
    || (ALIGN[version] && Math.abs(r - ALIGN[version]) <= 2 && Math.abs(c - ALIGN[version]) <= 2);
  const flip = [(r, c) => (r + c) % 2 === 0, (r) => r % 2 === 0, (r, c) => c % 3 === 0, (r, c) => (r + c) % 3 === 0,
    (r, c) => (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0, (r, c) => ((r * c) % 2) + ((r * c) % 3) === 0,
    (r, c) => (((r * c) % 2) + ((r * c) % 3)) % 2 === 0, (r, c) => (((r + c) % 2) + ((r * c) % 3)) % 2 === 0][mask];
  const bits = [];
  let upward = true;
  for (let col = n - 1; col > 0; col -= 2) {
    if (col === 6) col--;
    for (let i = 0; i < n; i++) {
      const r = upward ? n - 1 - i : i;
      for (const c of [col, col - 1]) if (!fn(r, c)) bits.push(m[r][c] !== flip(r, c) ? 1 : 0);
    }
    upward = !upward;
  }
  const [total, ecc, blocks] = LEVEL_M[version];
  const words = [];
  for (let i = 0; i + 8 <= total * 8; i += 8) words.push(bits.slice(i, i + 8).reduce((a, b) => (a << 1) | b, 0));
  const per = (total - ecc * blocks) / blocks, data = [];
  for (let b = 0; b < blocks; b++) {
    const d = [], e = [];
    for (let i = 0; i < per; i++) d.push(words[i * blocks + b]);
    for (let i = 0; i < ecc; i++) e.push(words[per * blocks + i * blocks + b]);
    if (!eq(qrInternals.rsEcc(d, ecc), e)) throw new Error(`block ${b}: error correction does not match`);
    data.push(...d);
  }
  const stream = data.flatMap((w) => [7, 6, 5, 4, 3, 2, 1, 0].map((i) => (w >> i) & 1));
  const read = (at, len) => stream.slice(at, at + len).reduce((a, b) => (a << 1) | b, 0);
  if (read(0, 4) !== 4) throw new Error('not byte mode');
  const len = read(4, 8);
  return { version, mask, text: new TextDecoder().decode(Uint8Array.from({ length: len }, (_, i) => read(12 + i * 8, 8))) };
}

const REFS = [
  ["AIYT", [
    "111111100000101111111",
    "100000101000101000001",
    "101110100110101011101",
    "101110100101101011101",
    "101110101111101011101",
    "100000100011001000001",
    "111111101010101111111",
    "000000000000000000000",
    "101010100010100010010",
    "001001011111010101110",
    "001001101101011101111",
    "100011010001110110000",
    "000111101111011101101",
    "000000001010001001110",
    "111111100100100011111",
    "100000100100001000010",
    "101110101010101011111",
    "101110100011010100010",
    "101110101011011100101",
    "100000100011110111010",
    "111111101001011100111"]],
  ["https://example.com", [
    "1111111010101010001111111",
    "1000001001101110101000001",
    "1011101011100100101011101",
    "1011101001001110001011101",
    "1011101001010010001011101",
    "1000001011011010001000001",
    "1111111010101010101111111",
    "0000000001001011100000000",
    "1010001100111110100100101",
    "1101110011111101011101011",
    "1001011101110001010011101",
    "0100110011111100100101000",
    "0001111110101101101100001",
    "0110100011101001101100011",
    "1110111010001111111001101",
    "0000000101011010110111000",
    "1100101101000110111110010",
    "0000000010000110100010001",
    "1111111010110000101010001",
    "1000001000000101100010011",
    "1011101001011101111110011",
    "1011101001001000010010110",
    "1011101011001111110111011",
    "1000001001011011111110000",
    "1111111011100110101001001"]],
  ["aiyt://pair?host=192.168.0.44&code=abcde-fghij-klmno-pqrst&role=mac", [
    "1111111010010110111100111110101111111",
    "1000001001001010101101101010001000001",
    "1011101011100100110001101111001011101",
    "1011101001001110010101000100101011101",
    "1011101000011011010000001100001011101",
    "1000001010011001000001100110101000001",
    "1111111010101010101010101010101111111",
    "0000000000011110101011000001000000000",
    "1010001101011110111101001001000100101",
    "1111110000011110111000011111101100111",
    "1000111011111010110101110101011100101",
    "1001100111100001101000000011010111010",
    "0010101100001010100110110011001101010",
    "0111100110101011110110010011101100101",
    "1100101110101001000101111011000110101",
    "1010100000000100110110111001111001000",
    "1101101001011000010011111000011100010",
    "0001010010111110000011111001101100101",
    "1000101101100101011010010111110011001",
    "1010000000111100001110001011010110010",
    "1101011101011001100010100011101001011",
    "1000000001101001000111110111111101001",
    "0000111110000011011100010001100001101",
    "1110010011101100101101000010010110011",
    "0000111101010001111101011000001100001",
    "0101100100101110101000011101111101101",
    "1111001101110010101101010111011110101",
    "0010110010000101100000001010001111011",
    "1110111011010010100110100011111111011",
    "0000000010010111110110110110100010101",
    "1111111011101101100111111100101011001",
    "1000001001010010110110111001100010001",
    "1011101000001011010111100001111111001",
    "1011101001010110000010110001100010100",
    "1011101010101011001011010010000110001",
    "1000001000100000001110001001100111000",
    "1111111011010011100010111010111001001"]],
  ["aiyt://pair?host=10.0.0.7&code=k3j9x-p2m8w-q7z4n-r5t6y&role=pc&note=a-longer-payload-to-reach-version-6", [
    "11111110011000000101011101011011101111111",
    "10000010011101100010111110110000101000001",
    "10111010001100011010100000100111001011101",
    "10111010001010101110101010111011101011101",
    "10111010011111001110100100010010001011101",
    "10000010101010101111110010011001001000001",
    "11111110101010101010101010101010101111111",
    "00000000001101000101011010110110000000000",
    "10010110110100110010011101111001010100000",
    "00001000010001111110000000101000111001011",
    "01100011101011010001110001100011111010110",
    "01001001110000001011110001110001100110110",
    "10110011010011110100111011011110011000010",
    "01010101011011000110000011101101100001110",
    "00001011100101010110010100101000100011101",
    "00001101110011011100110001110101111010000",
    "10000011011000111101111010010100100101001",
    "01111000101000101000100111101000011000111",
    "11101110010110110010110011001000100010011",
    "10010101011000101111010110010110000001000",
    "01011010101001110110110001101000101101101",
    "01111101011000101110100001001000001100111",
    "11011011000101111101011000100011110010010",
    "01110000101101011011010001000010100100101",
    "00111011001111101111011001001101001000011",
    "10000101011111000101010000100011100000110",
    "10100111111000000100000101100100111001011",
    "10111100010110100100110111101110110010000",
    "00000111101000001110011100110100110100001",
    "01011100010111101010110111101110111000101",
    "10101011000100010010010010100100010110111",
    "00110001011100101110110000101101100001010",
    "10101110101000110001110111000001111110111",
    "00000000110101100010100011001100100011011",
    "11111110011011111101011001001010101011010",
    "10000010101101000101010011001010100010111",
    "10111010001101010000111101010100111110011",
    "10111010100001110101011010101101011010010",
    "10111010000110010110001100101011100011011",
    "10000010010110100100110111010101110000010",
    "11111110111100100010110100101110111001010"]]
];
for (const [text, rows] of REFS) {
  const ref = rows.map((r) => [...r].map((x) => x === '1'));
  const d = decode(ref);
  check(`decoder reads libqrencode's version ${d.version} code back (${text.length} bytes)`, d.text === text);
  const mine = qrMatrix(text, { mask: d.mask });
  check(`version ${d.version}, mask ${d.mask}: same modules as libqrencode for ${JSON.stringify(text.slice(0, 40))}`, mine.version === d.version && eq(mine.modules, ref));
  const auto = qrMatrix(text);
  check(`automatic mask ${auto.mask} decodes back`, decode(auto.modules).text === text);
}

// Round trips at every version, including UTF-8 and the longest that fits.
const lengths = [1, 14, 15, 26, 27, 42, 43, 62, 63, 84, 85, 106];
for (const n of lengths) {
  const text = Array.from({ length: n }, (_, i) => 'aiyt://pair?host=192.168.1.20&code=-é'[i % 37]).join('').slice(0, n);
  const bytes = new TextEncoder().encode(text).length;
  if (bytes > 106) continue;
  const q = qrMatrix(text);
  for (let mask = 0; mask < 8; mask++) {
    const d = decode(qrMatrix(text, { mask }).modules);
    if (d.text !== text || d.mask !== mask) check(`round trip ${n} chars, mask ${mask}`, false);
  }
  check(`${bytes} bytes: version ${q.version}, all 8 masks decode back`, true);
}
// Every version's exact capacity at level M (bytes): the last that fits and the first that needs the next version.
const CAP = [14, 26, 42, 62, 84, 106];
CAP.forEach((cap, i) => {
  const at = qrMatrix('x'.repeat(cap)), over = cap < 106 ? qrMatrix('x'.repeat(cap + 1)) : null;
  check(`${cap} bytes fit version ${i + 1}${over ? `, ${cap + 1} need version ${i + 2}` : ''}`, at.version === i + 1 && decode(at.modules).text === 'x'.repeat(cap) && (!over || (over.version === i + 2 && decode(over.modules).text === 'x'.repeat(cap + 1))));
});
let tooLong = false;
try { qrMatrix('x'.repeat(107)); } catch { tooLong = true; }
check('more than 106 bytes is refused', tooLong);
const svg = qrSvg('aiyt://pair?host=192.168.0.44&code=abcde-fghij-klmno-pqrst&role=pc');
check('SVG: 200px, white background, quiet zone of 4', svg.includes('width="200"') && svg.includes('viewBox="0 0 45 45"') && svg.includes('fill="#fff"') && svg.includes('M4 4h1v1h-1z'));

console.log(failed ? `${failed} failed` : 'All QR checks passed');
process.exit(failed ? 1 : 0);
