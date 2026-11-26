// Draw the pipe icon on a pixel grid to control its exact dark-mode
// accent colour and fixed dark background. The overhanging rim, narrower
// body, and hard highlight/shadow bands are easier to specify as grid cells
// than curved paths. Avoid gradients.
// Use Node's zlib and PNG chunks rather than adding an image toolchain for
// this small geometric drawing.
// Edit the source grid, run `node icons.mjs`, inspect the result, and commit
// all four PNGs. There is deliberately no grid-to-PNG consistency test:
// visual review already requires regeneration. A missed regeneration can
// ship a stale icon, visible on the phone.
import { deflateSync, crc32 } from 'node:zlib';
import { writeFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

// Allow a separate output directory for visual variants without replacing
// the shipped icons.
const OUT = process.argv[2] ?? join(dirname(fileURLToPath(import.meta.url)), 'public');

/** The icon's fixed dark ground is independent of the manifest's light background.
 * The base colour copies app.css's dark-mode `--accent`. PNG generation
 * does not read the stylesheet, so keep that colour copy in sync manually. */
const GROUND = [0x0b, 0x0b, 0x0b];
const BASE = [0x4f, 0xc2, 0xb2];
const LIGHT = [0x8a, 0xdd, 0xd2];
const DARK = [0x2c, 0x7d, 0x72];
const PALETTE = { '.': GROUND, M: BASE, L: LIGHT, D: DARK };

/** The rim overhangs the body by two cells per side to distinguish the
 * pipe from a bar. Use the same left highlight, centre base and right
 * shadow on rim and body so they appear to be one tube. A dark rim centre
 * looked like an empty hole on the near-black background, surrounded by
 * a bracket, rather than a pipe opening.
 * Extend the body to the bottom without a cap to suggest a continuing
 * pipe rather than a contained object. The maskable renderer insets the
 * whole grid to preserve its safe zone without changing this drawing. */
const PIPE = [
  '................',
  '.MMMMMMMMMMMMMM.',
  '.MLLMMMMMMMMDDM.',
  '.MLLMMMMMMMMDDM.',
  '.MLLMMMMMMMMDDM.',
  '.MMMMMMMMMMMMMM.',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
  '...MLLMMMMDDM...',
];

function chunk(type, body) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(body.length);
  const typed = Buffer.concat([Buffer.from(type, 'ascii'), body]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(typed) >>> 0);
  return Buffer.concat([len, typed, crc]);
}

/** The PNG encoder uses opaque truecolour, eight bits per channel. iOS
 * composites white behind transparent home-screen icons, which would replace the dark ground. */
function png(width, height, rgbAt) {
  const raw = Buffer.alloc(height * (1 + width * 3));
  let o = 0;
  for (let y = 0; y < height; y++) {
    raw[o++] = 0; // Use no PNG row filter for this flat-colour image.
    for (let x = 0; x < width; x++) {
      const [r, g, b] = rgbAt(x, y);
      raw[o++] = r;
      raw[o++] = g;
      raw[o++] = b;
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw, { level: 9 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

/** The `inset` fraction applies to each canvas edge. Maskable icons
 * guarantee only the middle 80% against platform cropping, so draw the
 * same pipe smaller. Use nearest-neighbour scaling to preserve hard pixel
 * edges rather than smoothing them. */
function render(size, inset) {
  const art = Math.round(size * (1 - inset * 2));
  const off = Math.round((size - art) / 2);
  const cell = art / PIPE.length;
  return png(size, size, (x, y) => {
    const gx = Math.floor((x - off) / cell);
    const gy = Math.floor((y - off) / cell);
    if (gy < 0 || gy >= PIPE.length || gx < 0 || gx >= PIPE[0].length) return GROUND;
    return PALETTE[PIPE[gy][gx]] ?? GROUND;
  });
}

const files = [
  ['icon-192.png', render(192, 0)],
  ['icon-512.png', render(512, 0)],
  // Inset by a tenth per side to keep the art in the middle 80% safe zone.
  ['icon-maskable-512.png', render(512, 0.1)],
  // iOS uses this file for home-screen icons rather than the manifest.
  // Transparent icons do not receive its normal corner rounding.
  ['apple-touch-icon.png', render(180, 0)],
];

for (const [name, buf] of files) {
  writeFileSync(join(OUT, name), buf);
  console.log(`${name.padEnd(24)} ${String(buf.length).padStart(6)} bytes`);
}
