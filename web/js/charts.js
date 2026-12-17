/**
 * osuPvM Pure SVG & Data Visualization Components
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

/**
 * Render an SVG Rating History line chart with RD confidence band.
 * @param {Array<{timestamp:string, rating:number, rd:number, matches_played:number}>} history
 * @param {{ keys?: number }} opts
 */
export function renderRatingHistoryChart(history, opts = {}) {
  const keys = opts.keys === 7 ? 7 : 4;
  const accent = keys === 7 ? '#f59e0b' : '#22d3ee';
  const bandFill = keys === 7 ? 'rgba(245, 158, 11, 0.11)' : 'rgba(34, 211, 238, 0.11)';

  if (!Array.isArray(history) || history.length === 0) {
    return `
      <div class="empty-state" style="padding: 36px 12px;">
        <span class="mono text-sm">No ranked rating history yet.</span>
        <span class="text-xs dim">Complete ranked matches in ${keys}K to plot your Glicko-2+ curve.</span>
      </div>
    `;
  }

  const W = 640;
  const H = 220;
  const pad = { top: 18, right: 18, bottom: 30, left: 48 };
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
    minY = Math.min(minY, p.rating - Math.min(p.rd * 0.5, 90));
    maxY = Math.max(maxY, p.rating + Math.min(p.rd * 0.5, 90));
  }
  if (maxY - minY < 100) {
    const mid = (minY + maxY) / 2;
    minY = mid - 55;
    maxY = mid + 55;
  }
  minY = Math.floor(minY / 25) * 25;
  maxY = Math.ceil(maxY / 25) * 25;

  const xOf = (i) =>
    pts.length === 1
      ? pad.left + plotW / 2
      : pad.left + (i / (pts.length - 1)) * plotW;
  const yOf = (val) =>
    pad.top + plotH - ((val - minY) / Math.max(1, maxY - minY)) * plotH;

  // Gridlines (4 ticks)
  const ticks = 4;
  let gridSvg = '';
  for (let t = 0; t <= ticks; t++) {
    const val = minY + ((maxY - minY) * t) / ticks;
    const y = yOf(val);
    gridSvg += `
      <line x1="${pad.left}" y1="${y.toFixed(1)}" x2="${W - pad.right}" y2="${y.toFixed(1)}"
            stroke="rgba(255,255,255,0.07)" stroke-width="1" />
      <text x="${pad.left - 8}" y="${(y + 3.5).toFixed(1)}" text-anchor="end"
            fill="#667085" font-family="JetBrains Mono, monospace" font-size="10">${Math.round(val)}</text>
    `;
  }

  // RD Band polygon (half-RD visual envelope so graph remains legible)
  let bandSvg = '';
  if (pts.length >= 2) {
    const upper = pts.map((p, i) => `${xOf(i).toFixed(1)},${yOf(p.rating + Math.min(p.rd * 0.5, 90)).toFixed(1)}`);
    const lower = pts
      .slice()
      .reverse()
      .map((p, revIdx) => {
        const i = pts.length - 1 - revIdx;
        return `${xOf(i).toFixed(1)},${yOf(p.rating - Math.min(p.rd * 0.5, 90)).toFixed(1)}`;
      });
    bandSvg = `<polygon points="${upper.concat(lower).join(' ')}" fill="${bandFill}" />`;
  }

  // Main polyline
  const linePoints = pts.map((p, i) => `${xOf(i).toFixed(1)},${yOf(p.rating).toFixed(1)}`).join(' ');
  const lineSvg =
    pts.length >= 2
      ? `<polyline points="${linePoints}" fill="none" stroke="${accent}" stroke-width="2.2" stroke-linejoin="round" stroke-linecap="round" />`
      : '';

  // Data markers with native tooltips
  const showEvery = pts.length > 24 ? Math.ceil(pts.length / 20) : 1;
  let dotsSvg = '';
  for (let i = 0; i < pts.length; i++) {
    const p = pts[i];
    const isLast = i === pts.length - 1;
    if (!isLast && i % showEvery !== 0) continue;
    const cx = xOf(i).toFixed(1);
    const cy = yOf(p.rating).toFixed(1);
    const r = isLast ? 4 : 2.6;
    const tip = `Match #${p.matches} · ${Math.round(p.rating)} ± ${Math.round(p.rd)}${p.ts ? ' (' + fmtShortDate(p.ts) + ')' : ''}`;
    dotsSvg += `
      <circle cx="${cx}" cy="${cy}" r="${r}" fill="${isLast ? accent : '#14171e'}" stroke="${accent}" stroke-width="1.8">
        <title>${esc(tip)}</title>
      </circle>
    `;
  }

  // X-axis labels (first, middle, last)
  const xLabelIndices =
    pts.length === 1
      ? [0]
      : pts.length === 2
        ? [0, 1]
        : [0, Math.floor((pts.length - 1) / 2), pts.length - 1];
  let xLabelsSvg = '';
  for (const idx of xLabelIndices) {
    const p = pts[idx];
    const x = xOf(idx);
    const anchor = idx === 0 && pts.length > 1 ? 'start' : idx === pts.length - 1 && pts.length > 1 ? 'end' : 'middle';
    const label = fmtShortDate(p.ts) || `#${p.matches}`;
    xLabelsSvg += `
      <text x="${x.toFixed(1)}" y="${H - 8}" text-anchor="${anchor}"
            fill="#667085" font-family="JetBrains Mono, monospace" font-size="10">${esc(label)}</text>
    `;
  }

  return `
    <div class="chart-wrap">
      <svg class="chart-svg" viewBox="0 0 ${W} ${H}" role="img" aria-label="${keys}K rating history chart">
        ${gridSvg}
        ${bandSvg}
        ${lineSvg}
        ${dotsSvg}
        ${xLabelsSvg}
      </svg>
    </div>
  `;
}

/**
 * Render 25-bin SVG Hit-Error Histogram spanning [-100ms, +100ms] (8ms per bin).
 * @param {number[]} histogram - 25 bin counts
 * @param {number} meanOffsetMs
 * @param {number} ur
 */
export function renderHitErrorHistogram(histogram, meanOffsetMs = 0, ur = 0) {
  const bins = Array.isArray(histogram) && histogram.length === 25
    ? histogram.map((n) => Number(n) || 0)
    : new Array(25).fill(0);

  const maxCount = Math.max(1, ...bins);
  const W = 520;
  const H = 176;
  const pad = { top: 20, right: 14, bottom: 28, left: 14 };
  const plotW = W - pad.left - pad.right;
  const plotH = H - pad.top - pad.bottom;
  const binW = plotW / 25;

  const msToX = (ms) => {
    const clamped = Math.max(-100, Math.min(100, ms));
    return pad.left + ((clamped + 100) / 200) * plotW;
  };

  let barsSvg = '';
  for (let i = 0; i < 25; i++) {
    const count = bins[i];
    const binStart = -100 + i * 8;
    const binEnd = binStart + 8;
    const binMid = binStart + 4;
    const barH = count > 0 ? Math.max(2, (count / maxCount) * plotH) : 0;
    const x = pad.left + i * binW + 1.5;
    const y = pad.top + plotH - barH;
    const w = Math.max(2, binW - 3);

    let fill = '#10b981'; // center [-20, +20]
    if (Math.abs(binMid) > 52) {
      fill = '#ef4444';
    } else if (binMid < -16) {
      fill = '#22d3ee'; // early
    } else if (binMid > 16) {
      fill = '#f59e0b'; // late
    }

    barsSvg += `
      <rect x="${x.toFixed(1)}" y="${y.toFixed(1)}" width="${w.toFixed(1)}" height="${barH.toFixed(1)}" rx="2" fill="${fill}" opacity="${count > 0 ? '0.9' : '0'}">
        <title>${binStart >= 0 ? '+' : ''}${binStart}ms to ${binEnd >= 0 ? '+' : ''}${binEnd}ms: ${count} hits</title>
      </rect>
    `;
  }

  const zeroX = msToX(0);
  const meanX = msToX(Number(meanOffsetMs) || 0);
  const meanLabel = `${meanOffsetMs >= 0 ? '+' : ''}${Number(meanOffsetMs || 0).toFixed(1)}ms`;

  const ticks = [-100, -50, 0, 50, 100];
  let axisSvg = `<line x1="${pad.left}" y1="${pad.top + plotH}" x2="${W - pad.right}" y2="${pad.top + plotH}" stroke="rgba(255,255,255,0.12)" stroke-width="1" />`;
  for (const t of ticks) {
    const tx = msToX(t);
    const label = t === 0 ? '0ms' : `${t > 0 ? '+' : ''}${t}ms`;
    axisSvg += `
      <line x1="${tx.toFixed(1)}" y1="${pad.top + plotH}" x2="${tx.toFixed(1)}" y2="${pad.top + plotH + 4}" stroke="rgba(255,255,255,0.18)" />
      <text x="${tx.toFixed(1)}" y="${H - 7}" text-anchor="middle" fill="${t === 0 ? '#f3f5f8' : '#667085'}" font-family="JetBrains Mono, monospace" font-size="10">${label}</text>
    `;
  }

  return `
    <div class="chart-wrap">
      <svg class="chart-svg" viewBox="0 0 ${W} ${H}" role="img" aria-label="Hit error histogram, UR ${Number(ur || 0).toFixed(1)}, mean offset ${meanLabel}">
        <line x1="${zeroX.toFixed(1)}" y1="${pad.top}" x2="${zeroX.toFixed(1)}" y2="${pad.top + plotH}"
              stroke="rgba(255,255,255,0.22)" stroke-dasharray="3,3" stroke-width="1" />
        ${barsSvg}
        <line x1="${meanX.toFixed(1)}" y1="${pad.top - 4}" x2="${meanX.toFixed(1)}" y2="${pad.top + plotH}"
              stroke="#f3f5f8" stroke-width="1.5" />
        <text x="${Math.min(W - 44, Math.max(44, meanX)).toFixed(1)}" y="11" text-anchor="middle"
              fill="#f3f5f8" font-family="JetBrains Mono, monospace" font-size="10">μ ${esc(meanLabel)}</text>
        <text x="${pad.left + 2}" y="11" text-anchor="start" fill="#22d3ee" font-family="JetBrains Mono, monospace" font-size="9.5">EARLY</text>
        <text x="${W - pad.right - 2}" y="11" text-anchor="end" fill="#f59e0b" font-family="JetBrains Mono, monospace" font-size="9.5">LATE</text>
        ${axisSvg}
      </svg>
    </div>
  `;
}

/**
 * Render per-column accuracy/UR/miss lane bars + Left vs Right hand summary.
 */
export function renderColumnBreakdown(columns, hands) {
  const cols = Array.isArray(columns) ? columns : [];
  const keys = cols.length === 7 ? 7 : 4;
  const splitIdx = Math.floor(cols.length / 2);

  let worstCol = null;
  for (const c of cols) {
    if (!worstCol || c.accuracy < worstCol.accuracy) worstCol = c;
  }

  const leftHandHtml = hands
    ? `
      <div class="hand-summary-row">
        <div class="hand-stat">
          <span class="muted">Left Hand</span>
          <span class="mono">
            <strong>${Number(hands.left_acc || 0).toFixed(2)}%</strong>
            <span class="dim"> · ${Number(hands.left_ur || 0).toFixed(1)} UR · ${hands.left_misses || 0}m</span>
          </span>
        </div>
        <div class="hand-stat">
          <span class="muted">Right Hand</span>
          <span class="mono">
            <strong>${Number(hands.right_acc || 0).toFixed(2)}%</strong>
            <span class="dim"> · ${Number(hands.right_ur || 0).toFixed(1)} UR · ${hands.right_misses || 0}m</span>
          </span>
        </div>
      </div>
    `
    : '';

  const lanesHtml = cols
    .map((c, idx) => {
      const acc = Number(c.accuracy || 0);
      // Visually map 82%..100% into 14%..100% bar height so lane drops stand out clearly
      const pctHeight = Math.max(10, Math.min(100, ((acc - 80) / 20) * 100));
      const isWorst = worstCol && c.col === worstCol.col && acc < 98.5;
      const barColor =
        isWorst || acc < 92
          ? '#ef4444'
          : acc >= 97
            ? '#10b981'
            : c.hand === 'Left'
              ? '#22d3ee'
              : '#f59e0b';
      const off = Number(c.mean_offset_ms || 0);
      const offStr = `${off >= 0 ? '+' : ''}${off.toFixed(1)}ms`;
      const handSplitClass = idx === splitIdx && idx > 0 ? ' is-hand-split' : '';
      return `
        <div class="lane-cell${handSplitClass}" title="Column ${c.col} (${esc(c.hand)} hand): ${acc.toFixed(2)}% acc, ${Number(c.ur || 0).toFixed(1)} UR, ${offStr}, ${c.misses || 0} misses">
          <span class="mono text-xs ${isWorst ? 'c-coral' : 'muted'}">K${c.col}</span>
          <div class="lane-bar-track">
            <div class="lane-bar-fill" style="height: ${pctHeight.toFixed(1)}%; background: ${barColor};"></div>
          </div>
          <span class="lane-acc ${isWorst ? 'c-coral' : ''}">${acc.toFixed(1)}%</span>
          <span class="lane-meta">
            ${Number(c.ur || 0).toFixed(0)} UR<br/>
            ${offStr}<br/>
            <span class="${c.misses > 0 ? 'c-coral' : 'dim'}">${c.misses || 0} miss</span>
          </span>
        </div>
      `;
    })
    .join('');

  return `
    ${leftHandHtml}
    <div class="col-lanes cols-${keys}">
      ${lanesHtml}
    </div>
  `;
}

export const SKILL_DEFS = [
  { key: 'stream', label: 'Stream' },
  { key: 'chordstream', label: 'Chordstream' },
  { key: 'jack', label: 'Jack' },
  { key: 'tech', label: 'Tech' },
  { key: 'ln', label: 'LN' },
  { key: 'stamina', label: 'Stamina' },
];

export function findWeakestSkill(skills) {
  if (!skills) return SKILL_DEFS[0];
  let weakest = SKILL_DEFS[0];
  let minVal = Number(skills[weakest.key] ?? 0);
  for (const def of SKILL_DEFS) {
    const v = Number(skills[def.key] ?? 0);
    if (v < minVal) {
      minVal = v;
      weakest = def;
    }
  }
  return { ...weakest, value: minVal };
}

/**
 * Render 6-axis Skillset Offset diverging bars centered at 0.
 * @param {Record<string, number>} skills
 * @param {number} baseRating
 */
export function renderSkillOffsets(skills, baseRating = 1500) {
  const s = skills || {};
  const values = SKILL_DEFS.map((d) => ({
    ...d,
    val: Number(s[d.key] ?? 0),
  }));

  const maxAbs = Math.max(60, ...values.map((v) => Math.abs(v.val)));
  let weakestKey = values[0].key;
  let strongestKey = values[0].key;
  let minV = values[0].val;
  let maxV = values[0].val;
  for (const item of values) {
    if (item.val < minV) {
      minV = item.val;
      weakestKey = item.key;
    }
    if (item.val > maxV) {
      maxV = item.val;
      strongestKey = item.key;
    }
  }

  const allFlat = values.every((v) => Math.abs(v.val) < 0.5);

  const rows = values
    .map((item) => {
      const pct = Math.min(50, (Math.abs(item.val) / maxAbs) * 48);
      const isPos = item.val >= 0;
      const leftPct = isPos ? 50 : 50 - pct;
      const color = item.val > 0.5 ? '#10b981' : item.val < -0.5 ? '#ef4444' : '#667085';
      const sign = item.val > 0 ? '+' : '';
      const eff = Math.round(baseRating + item.val);
      const cls =
        !allFlat && item.key === weakestKey
          ? ' is-weakest'
          : !allFlat && item.key === strongestKey
            ? ' is-strongest'
            : '';

      return `
        <div class="skill-row" title="${item.label}: ${sign}${item.val.toFixed(1)} vs overall (effective ${eff})">
          <span class="skill-name${cls}">${item.label}</span>
          <div class="skill-track">
            <span class="skill-center-line"></span>
            <span class="skill-fill" style="left: ${leftPct.toFixed(1)}%; width: ${Math.max(pct, 1).toFixed(1)}%; background: ${color};"></span>
          </div>
          <span class="skill-val" style="color: ${color};">${sign}${item.val.toFixed(0)}</span>
        </div>
      `;
    })
    .join('');

  return `<div class="skill-bars">${rows}</div>`;
}
