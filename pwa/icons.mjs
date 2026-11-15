// The app's icon: a pipe, drawn as pixel art and rasterised here.
//
// Written by hand rather than generated or traced, for reasons that are about
// this icon specifically. It is eight rectangles and a mouth — geometry, not
// illustration — so the drawing is the easy part and the colour is the part
// that has to be exact: the turquoise is the app's own dark accent
// (`--accent` in app.css) against the ground the manifest declares. An image
// that is approximately that colour is approximately wrong forever.
//
// Pixel art rather than curves because that is what the form is. A Mario pipe
// reads from its proportions — a wide rim overhanging a narrower body, hard
// highlight and shadow bands, no gradients — and all of those are free in a
// grid and fiddly in a path.
//
// No dependency. PNG is a signature, three chunks and a zlib stream, and node
// has zlib. `crates/proto` is not the only place in this repository where a
// dependency has a cost: the PWA ships no framework and vendors its crypto,
// and an image toolchain to draw twelve rectangles would be the largest thing
// in its tree.
//
// The grid below is the source. Edit it, run `node icons.mjs`, commit the
// PNGs — all four of them.
//
// Nothing tests that the committed PNGs match the grid, deliberately. A PNG
// cannot be edited by hand, so anyone changing this icon comes through here,
// and pixel art cannot be judged without regenerating to look at it — the
// workflow already forces what such a test would check. The failure it would
// catch is a shipped icon one revision stale, which is visible on the phone.
import { deflateSync, crc32 } from 'node:zlib';
import { writeFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

// Defaults to `public/`; takes a destination so a variant can be rendered
// somewhere else without touching what ships.
const OUT = process.argv[2] ?? join(dirname(fileURLToPath(import.meta.url)), 'public');

/** The ground the manifest declares, and the accent the app renders in dark
 *  mode (`app.css`'s `--accent` inside `prefers-color-scheme: dark`). Both are
 *  duplicated here deliberately and both are checked by a test — a PNG cannot
 *  read a stylesheet, so the only alternative to a copy is a copy nobody
 *  notices has drifted. */
const GROUND = [0x0b, 0x0b, 0x0b];
const BASE = [0x4f, 0xc2, 0xb2];
const LIGHT = [0x8a, 0xdd, 0xd2];
const DARK = [0x2c, 0x7d, 0x72];
const PALETTE = { '.': GROUND, M: BASE, L: LIGHT, D: DARK };

/** Sixteen squares a side. The rim overhangs the body by two on each side,
 *  which is the proportion that carries the whole read: nothing else
 *  distinguishes a pipe from a bar.
 *
 *  Rim and body are the same three tones in the same order — highlight left,
 *  base, shade right — so the rim is a wider length of the same tube rather
 *  than a separate object stuck on top. An earlier version darkened the rim's
 *  centre to suggest an opening, and it read as a hole punched through the
 *  icon: the eye takes a dark patch on a near-black ground as absence, and the
 *  rim around it as a bracket.
 *
 *  The body runs to the bottom row and is not capped. A pipe with a visible
 *  bottom edge is an object sitting in a box; one that leaves the frame is a
 *  pipe going somewhere, which is the whole of what this product is. The
 *  maskable variant insets the entire grid, so it keeps its safe zone without
 *  the drawing needing to know. */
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

/** Truecolour, eight bits, no alpha — the ground is opaque on purpose. iOS
 *  composites its own background behind a transparent home-screen icon, and
 *  the one it picks is white, which is the whole of what this icon is not. */
function png(width, height, rgbAt) {
  const raw = Buffer.alloc(height * (1 + width * 3));
  let o = 0;
  for (let y = 0; y < height; y++) {
    raw[o++] = 0; // filter: none. The image is flat colour; filtering buys nothing.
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

/** `inset` is how much of the canvas the art leaves empty on each side, as a
 *  fraction. A maskable icon is cropped to whatever shape the platform likes —
 *  a circle, a squircle — and only the middle 80% is guaranteed to survive, so
 *  the maskable variant draws the same pipe smaller rather than a different
 *  pipe. Nearest-neighbour scaling throughout: this is pixel art, and a smooth
 *  filter would turn its hard edges into the mush it exists to avoid. */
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
  // The safe zone is the middle 80%, so the art is inset a tenth each side.
  ['icon-maskable-512.png', render(512, 0.1)],
  // iOS reads this and nothing else for a home-screen icon, and never rounds
  // its own corners onto a transparent one.
  ['apple-touch-icon.png', render(180, 0)],
];

for (const [name, buf] of files) {
  writeFileSync(join(OUT, name), buf);
  console.log(`${name.padEnd(24)} ${String(buf.length).padStart(6)} bytes`);
}
