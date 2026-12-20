/**
 * osuPvM Pure SVG Rating Plot (QuaverPvM aesthetic)
 * Zero external charting libraries · Crisp at all DPIs
 */

function esc(str) {
  return String(str ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function fmtShortDate(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

export const SKILL_DEFS = [
  { key: 'stream', label: 'Stream' },
  { key: 'chordstream', label: 'Chordstream' },
  { key: 'jack', label: 'Jack' },
  { key: 'tech', label: 'Tech' },
  { key: 'ln', label: 'LN' },
  { key: 'stamina', label: 'Stamina' },
];

const RANK_COLOR_MAP = {
  X: '#f38bc6',
  U: '#ffa8a8',
  SS: '#ffc8a8',
  'S+': '#ffe093',
  S: '#ffe8a8',
  'S-': '#fff0be',
  'A+': '#b4f88f',
  A: '#c8f98f',
  'A-': '#d3f8a9',
  'B+': '#8ac9e8',
  B: '#9ad3ee',
  'B-': '#aedef4',
  'C+': '#b8c0cc',
  C: '#b8c0cc',
  'C-': '#b8c0cc',
  'D+': '#d68c8c',
  D: '#d68c8c',
  Z: '#888888',
};

export function rankColorHex(rank) {
  return RANK_COLOR_MAP[rank] || '#888888';
}

/**
 * Render a clean full-width SVG Rating History plot matching QuaverPvM's profile graph.
 * @param {Array<{timestamp:string, rating:number, rd:number, matches_played:number}>} history
 * @param {{ keys?: number, rank?: string }} opts
 */
export function renderRatingHistoryChart(history, opts = {}) {
  const keys = opts.keys === 7 ? 7 : 4;
  const fallbackAccent = keys === 7 ? '#ffe093' : '#8ac9e8';
  const dotColor = opts.rank && RANK_COLOR_MAP[opts.rank] ? RANK_COLOR_MAP[opts.rank] : fallbackAccent;

  if (!Array.isArray(history) || history.length === 0) {
    return `
      <div class="empty-state">
        <span>No ranked rating history yet.</span>
        <span class="light-font">Complete ranked matches in ${keys}K to plot your rating curve.</span>
      </div>
    `;
  }

  const W = 780;
  const H = 240;
  const pad = { top: 20, right: 20, bottom: 32, left: 54 };
  const plotW = W - pad.left - pad.right;
  const plotH = H - pad.top - pad.bottom;

  const pts = history.map((h, i) => ({
    idx: i,
    rating: Number(h.rating) || 1500,
    rd: Number(h.rd) || 0,
    matches: Number(h.matches_played) || i + 1,
    ts: h.timestamp || '',
  }));

  let minY = Infinity;
  let maxY = -Infinity;
  for (const p of pts) {
    minY = Math.min(minY, p.rating);
    maxY = Math.max(maxY, p.rating);
  }
  const span = Math.max(80, maxY - minY);
  minY = Math.floor((minY - span * 0.16) / 25) * 25;
  maxY = Math.ceil((maxY + span * 0.16) / 25) * 25;

  const xOf = (i) =>
    pts.length === 1
      ? pad.left + plotW / 2
      : pad.left + (i / (pts.length - 1)) * plotW;
  const yOf = (val) =>
    pad.top + plotH - ((val - minY) / Math.max(1, maxY - minY)) * plotH;

  const ticks = 4;
  let gridSvg = '';
  for (let t = 0; t <= ticks; t++) {
    const val = minY + ((maxY - minY) * t) / ticks;
    const y = yOf(val);
    gridSvg += `
      <line x1="${pad.left}" y1="${y.toFixed(1)}" x2="${W - pad.right}" y2="${y.toFixed(1)}"
            stroke="rgba(255,255,255,0.12)" stroke-width="1" />
      <text x="${pad.left - 10}" y="${(y + 4).toFixed(1)}" text-anchor="end"
            fill="#9a9a9a" font-family="JetBrains Mono, monospace" font-size="11">${Math.round(val)}</text>
    `;
  }

  const linePoints = pts.map((p, i) => `${xOf(i).toFixed(1)},${yOf(p.rating).toFixed(1)}`).join(' ');
  const lineSvg =
    pts.length >= 2
      ? `<polyline points="${linePoints}" fill="none" stroke="rgba(255,255,255,0.65)" stroke-width="2" stroke-linejoin="round" stroke-linecap="round" />`
      : '';

  const showEvery = pts.length > 32 ? Math.ceil(pts.length / 26) : 1;
  let dotsSvg = '';
  for (let i = 0; i < pts.length; i++) {
    const p = pts[i];
    const isLast = i === pts.length - 1;
    if (!isLast && i % showEvery !== 0) continue;
    const cx = xOf(i).toFixed(1);
    const cy = yOf(p.rating).toFixed(1);
    const r = isLast ? 4.5 : 3.2;
    const tip = `Match #${p.matches} · ${Math.round(p.rating)} ± ${Math.round(p.rd)}${p.ts ? ' (' + fmtShortDate(p.ts) + ')' : ''}`;
    dotsSvg += `
      <circle cx="${cx}" cy="${cy}" r="${r}" fill="${dotColor}" stroke="#232323" stroke-width="1.2">
        <title>${esc(tip)}</title>
      </circle>
    `;
  }

  const xLabelIndices =
    pts.length === 1
      ? [0]
      : pts.length === 2
        ? [0, 1]
        : [0, Math.floor((pts.length - 1) / 2), pts.length - 1];
  const sameDate =
    pts.length > 1 &&
    fmtShortDate(pts[0].ts) &&
    fmtShortDate(pts[0].ts) === fmtShortDate(pts[pts.length - 1].ts);
  let xLabelsSvg = '';
  for (const idx of xLabelIndices) {
    const p = pts[idx];
    const x = xOf(idx);
    const anchor = idx === 0 && pts.length > 1 ? 'start' : idx === pts.length - 1 && pts.length > 1 ? 'end' : 'middle';
    const label = sameDate ? `#${p.matches}` : fmtShortDate(p.ts) || `#${p.matches}`;
    xLabelsSvg += `
      <text x="${x.toFixed(1)}" y="${H - 8}" text-anchor="${anchor}"
            fill="#9a9a9a" font-family="JetBrains Mono, monospace" font-size="11">${esc(label)}</text>
    `;
  }

  return `
    <div class="chart-wrap">
      <svg class="chart-svg" viewBox="0 0 ${W} ${H}" role="img" aria-label="${keys}K rating plot">
        ${gridSvg}
        ${lineSvg}
        ${dotsSvg}
        ${xLabelsSvg}
      </svg>
    </div>
  `;
}
