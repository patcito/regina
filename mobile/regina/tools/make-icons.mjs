// Writes Regina's own icon set, assets/icons/*.svg: one-colour template glyphs
// on a 24-point grid that app.forma names and each host tints. Drawn here from
// rectangles, circles and polylines, so every icon is this project's own.
//
//   bun tools/make-icons.mjs        (from mobile/regina)
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const out = join(dirname(fileURLToPath(import.meta.url)), '..', 'assets', 'icons');
mkdirSync(out, { recursive: true });

const f = (n) => Number(n.toFixed(2));
// A rounded rectangle, clockwise.
const rect = (x, y, w, h, r = 0) => {
  r = Math.min(r, w / 2, h / 2);
  if (!r) return `M${f(x)} ${f(y)}h${f(w)}v${f(h)}h${f(-w)}z`;
  return `M${f(x + r)} ${f(y)}h${f(w - 2 * r)}a${f(r)} ${f(r)} 0 0 1 ${f(r)} ${f(r)}v${f(h - 2 * r)}a${f(r)} ${f(r)} 0 0 1 ${f(-r)} ${f(r)}h${f(-(w - 2 * r))}a${f(r)} ${f(r)} 0 0 1 ${f(-r)} ${f(-r)}v${f(-(h - 2 * r))}a${f(r)} ${f(r)} 0 0 1 ${f(r)} ${f(-r)}z`;
};
// The same, counter-clockwise: a hole under the even-odd rule.
const hole = (x, y, w, h, r = 0) => {
  r = Math.min(r, w / 2, h / 2);
  if (!r) return `M${f(x)} ${f(y)}v${f(h)}h${f(w)}v${f(-h)}z`;
  return `M${f(x + r)} ${f(y)}a${f(r)} ${f(r)} 0 0 0 ${f(-r)} ${f(r)}v${f(h - 2 * r)}a${f(r)} ${f(r)} 0 0 0 ${f(r)} ${f(r)}h${f(w - 2 * r)}a${f(r)} ${f(r)} 0 0 0 ${f(r)} ${f(-r)}v${f(-(h - 2 * r))}a${f(r)} ${f(r)} 0 0 0 ${f(-r)} ${f(-r)}z`;
};
// Ink runs clockwise and holes counter-clockwise, so the default non-zero rule
// keeps overlapping ink solid and cuts only the holes.
const circle = (cx, cy, r) => `M${f(cx - r)} ${f(cy)}a${f(r)} ${f(r)} 0 1 1 ${f(2 * r)} 0a${f(r)} ${f(r)} 0 1 1 ${f(-2 * r)} 0z`;
const ring = (cx, cy, r, w) => circle(cx, cy, r) + `M${f(cx - r + w)} ${f(cy)}a${f(r - w)} ${f(r - w)} 0 1 0 ${f(2 * (r - w))} 0a${f(r - w)} ${f(r - w)} 0 1 0 ${f(-2 * (r - w))} 0z`;
// A stroked polyline as a filled outline: each segment a rotated rectangle, joints round.
const stroke = (pts, w = 2) => {
  let d = '';
  for (let i = 0; i + 1 < pts.length; i++) {
    const [x1, y1] = pts[i], [x2, y2] = pts[i + 1];
    const len = Math.hypot(x2 - x1, y2 - y1), nx = ((y2 - y1) / len) * (w / 2), ny = (-(x2 - x1) / len) * (w / 2);
    let q = [[x1 + nx, y1 + ny], [x2 + nx, y2 + ny], [x2 - nx, y2 - ny], [x1 - nx, y1 - ny]];
    // Clockwise on screen (y down) is a positive shoelace sum.
    const area = q.reduce((a, [x, y], k) => a + x * q[(k + 1) % 4][1] - q[(k + 1) % 4][0] * y, 0);
    if (area < 0) q = q.reverse();
    d += q.map(([x, y], k) => `${k ? 'L' : 'M'}${f(x)} ${f(y)}`).join('') + 'z';
  }
  for (const [x, y] of pts) d += circle(x, y, w / 2);
  return d;
};
const star = (cx, cy, rays, outer, inner, turn = 0) => {
  let d = '';
  for (let i = 0; i < rays * 2; i++) {
    const a = turn + (Math.PI * i) / rays, r = i % 2 ? inner : outer;
    d += `${i ? 'L' : 'M'}${f(cx + r * Math.sin(a))} ${f(cy - r * Math.cos(a))}`;
  }
  return d + 'z';
};

const icons = {
  // What runs in a terminal (white on the row's coloured tile). Claude Code has none here: its one
  // logo is the program table's picture, assets/icons/programs/claude.svg (regina-app AppKind::icon).
  'app-codex': ring(12, 12, 9.5, 2) + stroke([[8, 9], [11, 12], [8, 15]], 2) + rect(12, 14, 5, 2, 1),
  'app-gemini': star(12, 12, 4, 10, 2.6),
  'app-git': circle(7, 5.5, 2.5) + circle(7, 18.5, 2.5) + circle(17, 8.5, 2.5) + rect(6, 7, 2, 10) + stroke([[17, 10.5], [17, 12], [8, 15.5]], 2),
  'app-neovim': 'M4 5.5L7.5 3.5V18.5L4 20.5zM16.5 3.5L20 5.5V20.5L16.5 18.5zM7.5 3.5L16.5 15V18.5L7.5 7z',
  'app-shell': stroke([[5, 7], [10, 12], [5, 17]], 2.4) + rect(12, 16, 7, 2.4, 1.2),
  'app-generic': rect(3, 4, 18, 16, 3) + hole(5, 8, 14, 10, 1.5) + rect(7, 10, 6, 1.6, 0.8) + rect(7, 13.2, 9, 1.6, 0.8),
  // Machines.
  'host-desktop': rect(2, 3.5, 20, 13, 2) + hole(4, 5.5, 16, 9, 1) + rect(10, 16.5, 4, 3) + rect(7, 19, 10, 2, 1),
  'host-laptop': rect(4, 4.5, 16, 11, 2) + hole(6, 6.5, 12, 7, 1) + rect(1.5, 16.5, 21, 2.5, 1.2),
  // A folder group's glyph in the desktop sidebar: a folder's outline, its tab solid.
  folder: rect(2.5, 4.5, 8, 4.5, 1.5) + rect(2.5, 7, 19, 13, 2.2) + hole(4.4, 8.9, 15.2, 9.2, 1),
  'host-server': rect(3, 3, 18, 7.5, 2) + hole(4.8, 4.8, 14.4, 3.9, 1) + rect(3, 13.5, 18, 7.5, 2) + hole(4.8, 15.3, 14.4, 3.9, 1) + circle(16.5, 6.75, 1.1) + circle(16.5, 17.25, 1.1),
  offline: ring(12, 12, 9.5, 2) + stroke([[6, 6], [18, 18]], 2),
  // The desktop sidebar: its toggle (a window with a left column) and the agents panel's history.
  sidebar: rect(3, 4.5, 18, 15, 3) + hole(4.8, 6.3, 14.4, 11.4, 1.4) + rect(8.6, 4.5, 1.8, 15),
  history: ring(12, 12, 9, 2) + stroke([[12, 7], [12, 12], [15.6, 14.2]], 2),
  branch: stroke([[7, 5], [7, 14]], 2) + circle(7, 5, 2.2) + circle(17, 8, 2.2) + circle(7, 18, 2.2) + stroke([[17, 10], [17, 12.5], [7, 15]], 1.8),
  // Small controls.
  'chevron-right': stroke([[9, 5.5], [15.5, 12], [9, 18.5]], 2.4),
  'chevron-down': stroke([[5.5, 9], [12, 15.5], [18.5, 9]], 2.4),
  updown: stroke([[7.5, 9.5], [12, 5], [16.5, 9.5]], 2.2) + stroke([[7.5, 14.5], [12, 19], [16.5, 14.5]], 2.2),
  'filter-on': `M3 4.5h18l-7 8.2v6.3l-4 2v-8.3z`,
  qr: rect(3, 3, 7.5, 7.5, 1.5) + hole(5, 5, 3.5, 3.5) + rect(13.5, 3, 7.5, 7.5, 1.5) + hole(15.5, 5, 3.5, 3.5) + rect(3, 13.5, 7.5, 7.5, 1.5) + hole(5, 15.5, 3.5, 3.5) + rect(13.5, 13.5, 3, 3) + rect(18, 13.5, 3, 3) + rect(13.5, 18, 3, 3) + rect(18, 18, 3, 3) + rect(15.75, 15.75, 3, 3),
  'key-left': stroke([[19, 12], [5, 12]], 2.2) + stroke([[10.5, 6.5], [5, 12], [10.5, 17.5]], 2.2),
  'key-right': stroke([[5, 12], [19, 12]], 2.2) + stroke([[13.5, 6.5], [19, 12], [13.5, 17.5]], 2.2),
  'key-up': stroke([[12, 19], [12, 5]], 2.2) + stroke([[6.5, 10.5], [12, 5], [17.5, 10.5]], 2.2),
  'key-down': stroke([[12, 5], [12, 19]], 2.2) + stroke([[6.5, 13.5], [12, 19], [17.5, 13.5]], 2.2),
  // Settings rows (white on their tiles).
  'set-general': rect(4, 6, 16, 2, 1) + circle(9, 7, 2.6) + rect(4, 16, 16, 2, 1) + circle(15, 17, 2.6),
  'set-hosts': rect(2, 4, 13, 9, 1.5) + hole(3.8, 5.8, 9.4, 5.4, 0.8) + rect(9, 10, 13, 9, 1.5) + hole(10.8, 11.8, 9.4, 5.4, 0.8),
  'set-interface': ring(12, 12, 9, 2) + `M12 5a7 7 0 0 1 0 14z`,
  'set-themes': ring(12, 12, 9.5, 2) + circle(8.5, 9, 1.6) + circle(12.5, 7.5, 1.6) + circle(16, 10.5, 1.6) + circle(9, 14.5, 1.6),
  'set-terminal': rect(2.5, 4, 19, 16, 3) + hole(4.5, 6, 15, 12, 1.5) + stroke([[7.5, 9.5], [10, 12], [7.5, 14.5]], 1.8) + rect(11.5, 13.6, 5, 1.8, 0.9),
  'set-keyboard': rect(2, 6, 20, 12, 2.5) + hole(3.8, 7.8, 16.4, 8.4, 1.2) + [6, 9.5, 13, 16.5].map((x) => rect(x - 0.9, 9.4, 1.8, 1.8, 0.4)).join('') + rect(7, 13.2, 10, 1.8, 0.9),
  'set-developer': stroke([[9, 5], [5, 9], [5, 11], [3, 12], [5, 13], [5, 15], [9, 19]], 1.9) + stroke([[15, 5], [19, 9], [19, 11], [21, 12], [19, 13], [19, 15], [15, 19]], 1.9),
  'set-about': ring(12, 12, 9.5, 2) + circle(12, 7.6, 1.4) + rect(10.9, 10.3, 2.2, 7, 1.1),
  // Section status glyphs.
  'status-blocked': ring(12, 12, 9, 2) + rect(10.9, 6.8, 2.2, 6.6, 1.1) + circle(12, 16.4, 1.3),
  'status-done': ring(12, 12, 9, 2) + stroke([[7.8, 12.4], [10.8, 15.2], [16.4, 9.2]], 2),
  'status-running': ring(12, 12, 9, 2) + circle(12, 12, 3.6),
  'status-idle': ring(12, 12, 9, 2) + rect(8, 11, 8, 2, 1),
};

for (const [name, d] of Object.entries(icons)) {
  writeFileSync(join(out, `${name}.svg`), `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="${d}"/></svg>\n`);
}
console.log(`${Object.keys(icons).length} icons in ${out}`);
