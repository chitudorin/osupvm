import * as api from './api.js';
import { SKILL_DEFS, renderRatingHistoryChart } from './charts.js';

// ============================================================================
// Global Application State
// ============================================================================
const STORAGE_KEYS_KEY = 'osupvm_keys';

const state = {
  keys: Number(localStorage.getItem(STORAGE_KEYS_KEY)) === 7 ? 7 : 4,
  route: 'play', // 'play' | 'leaderboards' | 'maps' | 'profile' | 'guide'
  profileUserId: null,

  stats: null,
  devMode: false,
  oauthConfigured: false,

  loggedIn: false,
  user: null,
  ladder4k: null,
  ladder7k: null,

  // Active match & post-match
  ongoing: null, // { match, map, remaining_sec, expected_win_prob }
  lastResult: null, // { match_row, map, rating_delta, new_rating, message }
  autoPollEnabled: false,
  resignArmed: false,
  demoSimAcc: 96.2,
  demoSimPassed: true,

  // Practice controls (offset is inferred server-side from target_acc)
  practice: {
    skill: 'All',
    target_acc: 95.0,
  },

  // Leaderboards view
  lbTab: 'players', // 'players' | 'maps'
  lbPlayersAll: true,
  lbPlayers: [],
  lbMaps: [],
  lbSort: { key: 'rating', dir: 'desc' },

  // Maps view
  mapsSkill: 'All',
  mapsQuery: '',
  mapsList: [],
  mapsSort: { key: 'rating', dir: 'desc' },

  // Profile view
  profileData: null,
};

let timerInterval = null;
let autoPollInterval = null;
let mapsSearchTimer = null;

// ============================================================================
// Formatting & Utilities
// ============================================================================
function esc(val) {
  return String(val ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function rankClass(rank, block = false) {
  const r = String(rank || 'Z')
    .replaceAll('+', 'plus')
    .replaceAll('-', 'minus');
  return `${block ? 'rank-block' : 'rank-badge'} rank-${r}`;
}

function renderRankBadge(rank, block = false) {
  const r = rank || 'Z';
  const label = r === 'Z' ? '?' : r;
  const title = r === 'Z' ? 'Unranked (provisional)' : `Rank ${r}`;
  return `<span class="${rankClass(r, block)}" title="${esc(title)}">${esc(block ? label : r)}</span>`;
}

function renderAvatar(user, size = 'sm') {
  const cls = size === 'md' ? 'avatar-md' : 'avatar-sm';
  const name = (user && user.username) || '?';
  const initials = name.slice(0, 2).toUpperCase();
  if (user && user.avatar_url) {
    return `<span class="${cls}"><img src="${esc(user.avatar_url)}" alt="${esc(name)}" loading="lazy" /></span>`;
  }
  return `<span class="${cls}">${esc(initials)}</span>`;
}

function renderMapThumb(map, className = 'entity-thumb') {
  const setId = map && map.beatmapset_id ? Number(map.beatmapset_id) : 0;
  const label = map && map.keys ? `${map.keys}K` : '♪';
  if (!setId) {
    return `<span class="${className}">${esc(label)}</span>`;
  }
  const url = `https://assets.ppy.sh/beatmaps/${setId}/covers/list.jpg`;
  if (className === 'match-cover') {
    return `<img src="${url}" alt="" class="match-cover" loading="lazy" onerror="this.style.display='none'" />`;
  }
  return `<span class="${className}"><img src="${url}" alt="" loading="lazy" onerror="this.parentElement.textContent='${esc(label)}'" /></span>`;
}

function fmtDuration(sec) {
  const s = Math.max(0, Math.round(Number(sec) || 0));
  const m = Math.floor(s / 60);
  const r = s % 60;
  return `${m}:${String(r).padStart(2, '0')}`;
}

function fmtTimer(sec) {
  const s = Math.max(0, Math.floor(Number(sec) || 0));
  const m = Math.floor(s / 60);
  const r = s % 60;
  return `${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
}

function fmtRate(rate) {
  const n = Number(rate) || 1;
  return `${n.toFixed(2)}x`;
}

function fmtDelta(delta) {
  if (delta === null || delta === undefined || Number.isNaN(Number(delta))) return '—';
  const n = Number(delta);
  const sign = n > 0 ? '+' : '';
  return `${sign}${n.toFixed(1)}`;
}

function fmtWinRate(wins, total) {
  if (!total) return '0.0%';
  return `${((wins / total) * 100).toFixed(1)}%`;
}

function fmtDateRelative(iso) {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '—';
  const diffSec = Math.floor((Date.now() - d.getTime()) / 1000);
  if (diffSec < 60) return 'just now';
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  if (diffSec < 86400 * 7) return `${Math.floor(diffSec / 86400)}d ago`;
  return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

function currentLadder() {
  return state.keys === 7 ? state.ladder7k : state.ladder4k;
}

function keyTag(keys) {
  const k = Number(keys) === 7 ? 7 : 4;
  return `<span class="tag tag-${k}k">${k}K</span>`;
}

function showToast(message, type = 'info') {
  const region = document.getElementById('toast-region');
  if (!region) return;
  while (region.children.length >= 2) {
    region.firstElementChild.remove();
  }
  const el = document.createElement('div');
  el.className = `toast is-${type}`;
  el.textContent = message;
  region.appendChild(el);
  setTimeout(() => el.remove(), 3200);
}

function setBanner(message, type = 'error') {
  const slot = document.getElementById('banner-slot');
  if (!slot) return;
  if (!message) {
    slot.innerHTML = '';
    return;
  }
  slot.innerHTML = `
    <div class="alert-banner is-${type}">
      <span>${esc(message)}</span>
      <button type="button" class="btn btn-ghost btn-sm" id="dismiss-banner">Dismiss</button>
    </div>
  `;
  const btn = document.getElementById('dismiss-banner');
  if (btn) btn.addEventListener('click', () => setBanner(null));
}

function clearMatchIntervals() {
  if (timerInterval) {
    clearInterval(timerInterval);
    timerInterval = null;
  }
  if (autoPollInterval) {
    clearInterval(autoPollInterval);
    autoPollInterval = null;
  }
}

// ============================================================================
// Routing & Global Controls
// ============================================================================
function parseHash() {
  const raw = (window.location.hash || '#play').replace(/^#/, '');
  const [segment, param] = raw.split('/');
  const valid = ['play', 'leaderboards', 'maps', 'profile', 'guide'];
  const route = valid.includes(segment) ? segment : 'play';
  const profileUserId = route === 'profile' && param && /^\d+$/.test(param) ? Number(param) : null;
  return { route, profileUserId };
}

function navigate(hash) {
  if (window.location.hash === hash) {
    handleRouteChange();
  } else {
    window.location.hash = hash;
  }
}

async function handleRouteChange() {
  const { route, profileUserId } = parseHash();
  state.route = route;
  state.profileUserId = profileUserId;

  if (route !== 'play') {
    clearMatchIntervals();
  }

  updateHeaderNav();
  await loadAndRenderRoute();
}

function setKeys(nextKeys) {
  const k = nextKeys === 7 ? 7 : 4;
  if (state.keys === k) return;
  state.keys = k;
  localStorage.setItem(STORAGE_KEYS_KEY, String(k));
  document.body.dataset.keys = String(k);
  updateHeaderKeymode();
  renderHeaderAuth();
  loadAndRenderRoute();
}

function updateHeaderKeymode() {
  document.body.dataset.keys = String(state.keys);
  document.querySelectorAll('[data-keys-btn]').forEach((btn) => {
    const active = Number(btn.dataset.keysBtn) === state.keys;
    btn.classList.toggle('is-active', active);
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
  });
}

function updateHeaderNav() {
  document.querySelectorAll('[data-nav]').forEach((el) => {
    if (el.classList.contains('nav-link')) {
      el.classList.toggle('is-active', el.dataset.nav === state.route);
    }
  });
}

function renderHeaderAuth() {
  const host = document.getElementById('header-auth');
  if (!host) return;

  if (state.loggedIn && state.user) {
    const lad = currentLadder();
    const rank = lad ? lad.letter_rank : 'Z';
    const rating = lad ? Math.round(lad.rating) : '—';
    host.innerHTML = `
      <a href="#profile/${state.user.user_id}" class="auth-user-btn" title="View your profile">
        ${renderAvatar(state.user, 'sm')}
        <span class="auth-username">${esc(state.user.username)}</span>
        ${renderRankBadge(rank)}
        <span class="mono text-xs muted">${rating}</span>
      </a>
      <button type="button" class="header-auth-link" id="btn-logout">Logout</button>
    `;
    const btn = document.getElementById('btn-logout');
    if (btn) btn.addEventListener('click', handleLogout);
    return;
  }

  const oauthHref = state.oauthConfigured ? '/api/auth/osu' : '#play';
  const demoBtn = state.devMode
    ? `<button type="button" class="header-auth-link" id="btn-header-demo">Demo Login</button>`
    : '';
  host.innerHTML = `
    ${demoBtn}
    <a href="${oauthHref}" class="header-auth-link" id="btn-header-osu">Login</a>
  `;

  const headerDemo = document.getElementById('btn-header-demo');
  if (headerDemo) {
    headerDemo.addEventListener('click', () => {
      navigate('#play');
      setTimeout(() => {
        const inp = document.getElementById('demo-username-input');
        if (inp) inp.focus();
      }, 60);
    });
  }

  const headerOsu = document.getElementById('btn-header-osu');
  if (headerOsu && !state.oauthConfigured) {
    headerOsu.addEventListener('click', (e) => {
      e.preventDefault();
      showToast('osu! OAuth2 is not configured on this server — use Demo Login below.', 'info');
      navigate('#play');
    });
  }
}

// ============================================================================
// Data Loading & Actions
// ============================================================================
async function refreshSession() {
  const [statsRes, meRes] = await Promise.all([
    api.getStats().catch(() => null),
    api.getMe().catch(() => ({ logged_in: false })),
  ]);

  if (statsRes) {
    state.stats = statsRes.stats || null;
    state.devMode = Boolean(statsRes.dev_mode);
    state.oauthConfigured = Boolean(statsRes.oauth_configured);
  }
  if (meRes) {
    state.loggedIn = Boolean(meRes.logged_in);
    state.user = meRes.user || null;
    state.ladder4k = meRes.ladder_4k || null;
    state.ladder7k = meRes.ladder_7k || null;
    if (meRes.dev_mode !== undefined) state.devMode = Boolean(meRes.dev_mode);
    if (meRes.oauth_configured !== undefined) state.oauthConfigured = Boolean(meRes.oauth_configured);
  }

  if (state.loggedIn) {
    await refreshOngoingMatch();
  } else {
    state.ongoing = null;
  }

  renderHeaderAuth();
}

async function refreshOngoingMatch() {
  if (!state.loggedIn) {
    state.ongoing = null;
    return null;
  }
  try {
    const res = await api.getOngoingMatch();
    if (res && res.match) {
      state.ongoing = {
        match: res.match,
        map: res.map || null,
        remaining_sec: Number(res.remaining_sec ?? 600),
        expected_win_prob: res.expected_win_prob,
      };
    } else {
      state.ongoing = null;
    }
  } catch {
    state.ongoing = null;
  }
  return state.ongoing;
}

async function handleDemoLogin(username) {
  try {
    const clean = (username || '').trim() || 'LazerPlayer';
    await api.demoLogin(clean);
    state.lastResult = null;
    await refreshSession();
    showToast(`Signed in as ${state.user ? state.user.username : clean} (Demo Mode)`, 'success');
    await loadAndRenderRoute();
  } catch (err) {
    showToast(err.message, 'error');
  }
}

async function handleLogout() {
  try {
    clearMatchIntervals();
    await api.logout();
    state.loggedIn = false;
    state.user = null;
    state.ladder4k = null;
    state.ladder7k = null;
    state.ongoing = null;
    state.lastResult = null;
    state.autoPollEnabled = false;
    renderHeaderAuth();
    showToast('Signed out.', 'info');
    await loadAndRenderRoute();
  } catch (err) {
    showToast(err.message, 'error');
  }
}

async function handleQueueRanked() {
  try {
    state.lastResult = null;
    state.resignArmed = false;
    const res = await api.queueRanked(state.keys);
    state.ongoing = {
      match: res.match,
      map: res.map,
      remaining_sec: Number(res.remaining_sec ?? 600),
      expected_win_prob: null,
    };
    await refreshOngoingMatch();
    showToast(`Ranked ${state.keys}K match started — 10:00 on the clock.`, 'success');
    renderPlayView();
  } catch (err) {
    showToast(err.message, 'error');
  }
}

async function handleQueuePractice(customParams = null) {
  try {
    state.lastResult = null;
    state.resignArmed = false;
    const params = customParams || {
      keys: state.keys,
      skill: state.practice.skill,
      target_acc: state.practice.target_acc,
    };
    const res = await api.queuePractice(params);
    state.ongoing = {
      match: res.match,
      map: res.map,
      remaining_sec: Number(res.remaining_sec ?? 600),
      expected_win_prob: null,
    };
    await refreshOngoingMatch();
    showToast(`Practice ${params.keys}K match started (${params.skill}).`, 'success');
    renderPlayView();
  } catch (err) {
    showToast(err.message, 'error');
  }
}

async function handleSubmitScore(payload = {}, silent = false) {
  try {
    const res = await api.submitMatch(payload);
    if (!res.success) {
      if (res.match_row && state.ongoing && state.ongoing.match && res.match_row.match_id === state.ongoing.match.match_id) {
        const prevAcc = state.ongoing.match.accuracy;
        state.ongoing.match = res.match_row;
        if (prevAcc !== res.match_row.accuracy && state.route === 'play') {
          renderPlayView();
        }
      }
      if (!silent) {
        showToast(res.message || 'No qualifying osu!lazer score found yet.', 'info');
      }
      return false;
    }

    clearMatchIntervals();
    state.autoPollEnabled = false;
    state.resignArmed = false;

    const matchRow = res.match_row;
    state.lastResult = {
      match_row: matchRow,
      map: res.map || (state.ongoing && state.ongoing.map) || null,
      rating_delta: res.rating_delta,
      new_rating: res.new_rating,
      message: res.message,
    };

    state.ongoing = null;
    await refreshSession();

    const outcome = matchRow ? matchRow.result : 'DONE';
    showToast(
      res.message || `Match settled: ${outcome}`,
      outcome === 'WIN' ? 'success' : 'info'
    );
    renderPlayView();
    return true;
  } catch (err) {
    if (!silent) showToast(err.message, 'error');
    return false;
  }
}

async function handleResign() {
  if (!state.resignArmed) {
    state.resignArmed = true;
    renderPlayView();
    return;
  }
  const btn = document.getElementById('btn-resign');
  if (btn) {
    btn.disabled = true;
    btn.textContent = 'Settling…';
  }
  try {
    clearMatchIntervals();
    state.autoPollEnabled = false;
    state.resignArmed = false;
    const res = await api.resignMatch();
    const matchRow = res.match_row;
    state.lastResult = {
      match_row: matchRow,
      map: res.map || (state.ongoing && state.ongoing.map) || null,
      rating_delta: res.rating_delta,
      new_rating: res.new_rating,
      message: res.message || 'Match resigned.',
    };
    state.ongoing = null;
    await refreshSession();
    const outcome = matchRow ? matchRow.result : 'RESIGN';
    showToast(res.message || 'Match resigned.', outcome === 'WIN' ? 'success' : 'info');
    renderPlayView();
  } catch (err) {
    state.resignArmed = false;
    showToast(err.message, 'error');
    renderPlayView();
  }
}

// ============================================================================
// Route Dispatcher
// ============================================================================
async function loadAndRenderRoute() {
  const main = document.getElementById('app-main');
  if (!main) return;

  switch (state.route) {
    case 'play':
      if (state.loggedIn) await refreshOngoingMatch();
      renderPlayView();
      break;
    case 'leaderboards':
      await loadLeaderboardsView();
      break;
    case 'maps':
      await loadMapsView();
      break;
    case 'profile':
      await loadProfileView();
      break;
    case 'guide':
      renderGuideView();
      break;
    default:
      renderPlayView();
  }
}

// ============================================================================
// VIEW 1: PLAY (QuaverPvM Home / Lobby / Active Match / Post-Match)
// ============================================================================
function renderPlayView() {
  clearMatchIntervals();
  const main = document.getElementById('app-main');
  if (!main) return;

  if (!state.loggedIn) {
    renderPlayLoggedOut(main);
    return;
  }

  if (state.ongoing && state.ongoing.match) {
    renderActiveMatch(main);
    return;
  }

  if (state.lastResult && state.lastResult.match_row) {
    renderPostMatch(main);
    return;
  }

  renderPlayLobby(main);
}

function renderPlayLoggedOut(main) {
  const s = state.stats || {
    total_users: 0,
    active_24h_users: 0,
    total_maps_4k: 0,
    total_maps_7k: 0,
    total_matches: 0,
    matches_24h: 0,
  };

  const demoSection = state.devMode
    ? `
      <div class="demo-login-box">
        <div class="light-font">Local dev sandbox — sign in with any username</div>
        <form class="demo-form" id="demo-login-form">
          <input type="text" id="demo-username-input" class="input" placeholder="Username" value="LazerPlayer" maxlength="24" required />
          <button type="submit" class="btn btn-secondary">Demo Login</button>
        </form>
      </div>
    `
    : '';

  main.innerHTML = `
    <section class="home-hero">
      <h1 class="home-title">osuPvM</h1>
      <p class="home-subtitle">Clientless 4K &amp; 7K Player vs. Map for osu!lazer</p>
    </section>

    <section class="home-stats" aria-label="Live ladder statistics">
      <div>
        <div class="home-stat-label">Players</div>
        <div class="home-stat-val">${Number(s.total_users || 0).toLocaleString()}</div>
      </div>
      <div>
        <div class="home-stat-label">Active 24h</div>
        <div class="home-stat-val">${Number(s.active_24h_users || 0).toLocaleString()}</div>
      </div>
      <div>
        <div class="home-stat-label">4K Charts</div>
        <div class="home-stat-val">${Number(s.total_maps_4k || 0).toLocaleString()}</div>
      </div>
      <div>
        <div class="home-stat-label">7K Charts</div>
        <div class="home-stat-val">${Number(s.total_maps_7k || 0).toLocaleString()}</div>
      </div>
      <div>
        <div class="home-stat-label">Matches</div>
        <div class="home-stat-val">${Number(s.total_matches || 0).toLocaleString()}</div>
      </div>
    </section>

    <section class="home-features">
      <div class="home-feature">
        <h3>Player / Map Elo</h3>
        <p>You and every beatmap rate share the same continuous Glicko-2+ rating scale across separate 4K and 7K ladders.</p>
        <p>Queue Ranked to receive a chart near your rating, play it directly in <strong>osu!lazer</strong> with custom speed mods, and aim for <strong>95.0%</strong> accuracy within 10 minutes.</p>
      </div>
      <div class="home-feature">
        <h3>Practice Mode</h3>
        <p>Train unranked without affecting your rating. Pick a specific skillset (Stream, Chordstream, Jack, Tech, LN, or Stamina) and set your desired target accuracy.</p>
        <p>No desktop client, overlay, or Classic (osu!stable) scores — verified directly via osu! API v2.</p>
      </div>
    </section>

    <section class="home-cta">
      <a href="${state.oauthConfigured ? '/api/auth/osu' : '#play'}" class="home-cta-link" id="hero-osu-login">
        LOGIN TO PLAY
      </a>
      ${demoSection}
    </section>
  `;

  const demoForm = document.getElementById('demo-login-form');
  if (demoForm) {
    demoForm.addEventListener('submit', (e) => {
      e.preventDefault();
      const inp = document.getElementById('demo-username-input');
      handleDemoLogin(inp ? inp.value : 'LazerPlayer');
    });
  }

  const heroOsu = document.getElementById('hero-osu-login');
  if (heroOsu && !state.oauthConfigured) {
    heroOsu.addEventListener('click', (e) => {
      e.preventDefault();
      showToast('OSU_CLIENT_ID / OSU_CLIENT_SECRET are not set. Use Demo Login below.', 'info');
      const inp = document.getElementById('demo-username-input');
      if (inp) inp.focus();
    });
  }
}

function renderPlayLobby(main) {
  const lad = currentLadder();
  const rating = lad ? Math.round(lad.rating) : 1500;
  const rd = lad ? Math.round(lad.rd) : 150;
  const wins = lad ? lad.wins : 0;
  const played = lad ? lad.matches_played : 0;
  const losses = Math.max(0, played - wins);
  const rank = lad ? lad.letter_rank : 'Z';

  const skillOptions = ['All', ...SKILL_DEFS.map((d) => d.label)];

  main.innerHTML = `
    <section class="lobby-status">
      <div class="lobby-identity">
        ${renderAvatar(state.user, 'md')}
        <div>
          <div class="profile-name-row">
            <strong style="font-size:1.15rem;">${esc(state.user.username)}</strong>
            ${keyTag(state.keys)}
          </div>
          <div class="light-font mono" style="margin-top:3px;">
            ${lad && lad.global_rank ? `#${lad.global_rank}` : 'Provisional'} · <a href="#profile/${state.user.user_id}" class="link-underline">Profile</a>
          </div>
        </div>
      </div>

      <div class="lobby-metrics">
        <div class="entity-stats">
          <div class="entity-stats-row">
            <span class="entity-stats-left"><strong>${rating}</strong></span>
            <span class="entity-stats-sep">±</span>
            <span class="entity-stats-right">${rd}</span>
          </div>
          <div class="entity-stats-row">
            <span class="entity-stats-left c-win">${wins}W</span>
            <span class="entity-stats-sep">/</span>
            <span class="entity-stats-right c-loss">${losses}L</span>
          </div>
        </div>
        ${renderRankBadge(rank, true)}
      </div>
    </section>

    <hr class="section-hr" />

    <section class="queue-grid">
      <div class="queue-col">
        <h2>
          <span>Ranked</span>
          ${keyTag(state.keys)}
        </h2>
        <p class="queue-desc">
          Play a rated chart matched to your ${state.keys}K Elo. Continuous Glicko-2+ rewards accuracy margin around 95.0%.
        </p>
        <div class="spec-row">
          <div><span>Target</span><strong>95.0%</strong></div>
          <div><span>Window</span><strong>10:00</strong></div>
          <div><span>Client</span><strong>osu!lazer</strong></div>
        </div>
        <div>
          <button type="button" class="btn btn-accent btn-lg" id="btn-queue-ranked">
            Queue Ranked (${state.keys}K)
          </button>
        </div>
      </div>

      <div class="queue-col">
        <h2>
          <span>Practice</span>
          <span class="tag">Unranked</span>
        </h2>
        <p class="queue-desc">
          Pick a skillset and target accuracy without affecting your ranked rating.
        </p>

        <div class="field-group">
          <label>
            <span>Skillset</span>
            <span class="mono c-accent">${esc(state.practice.skill)}</span>
          </label>
          <div class="skill-chips" id="practice-skill-chips">
            ${skillOptions
              .map(
                (label) => `
              <button type="button" class="chip${state.practice.skill === label ? ' is-active' : ''}" data-practice-skill="${esc(label)}">
                ${esc(label)}
              </button>
            `
              )
              .join('')}
          </div>
        </div>

        <div class="field-group">
          <label for="practice-acc-slider">
            <span>Target Accuracy</span>
            <span class="mono" id="practice-acc-val">${Number(state.practice.target_acc).toFixed(1)}%</span>
          </label>
          <input type="range" id="practice-acc-slider" class="range-input" min="92" max="99" step="0.5" value="${state.practice.target_acc}" />
          <div class="range-scale"><span>92%</span><span>95.5%</span><span>99%</span></div>
        </div>

        <div>
          <button type="button" class="btn btn-secondary btn-lg" id="btn-queue-practice">
            Start Practice (${state.keys}K)
          </button>
        </div>
      </div>
    </section>
  `;

  document.getElementById('btn-queue-ranked').addEventListener('click', handleQueueRanked);
  document.getElementById('btn-queue-practice').addEventListener('click', () => handleQueuePractice());

  document.querySelectorAll('[data-practice-skill]').forEach((btn) => {
    btn.addEventListener('click', () => {
      state.practice.skill = btn.dataset.practiceSkill;
      renderPlayLobby(main);
    });
  });

  const accSlider = document.getElementById('practice-acc-slider');
  const accVal = document.getElementById('practice-acc-val');
  accSlider.addEventListener('input', () => {
    state.practice.target_acc = Number(accSlider.value);
    accVal.textContent = `${state.practice.target_acc.toFixed(1)}%`;
  });
}

function renderActiveMatch(main) {
  const { match, map, remaining_sec, expected_win_prob } = state.ongoing;
  const title = map ? map.title : `Beatmap #${match.beatmap_id}`;
  const artist = map ? map.artist : '';
  const version = map ? map.version : '';
  const creator = map ? map.creator : '';
  const beatmapId = match.beatmap_id;
  const beatmapsetId = map ? map.beatmapset_id : 0;

  const isRanked = match.mode === 'RANKED';
  const modeLabel = isRanked
    ? 'RANKED'
    : `PRACTICE${match.skill_focus ? ` · ${match.skill_focus}` : ''}`;

  const timerCls =
    remaining_sec <= 60 ? ' is-danger' : remaining_sec <= 120 ? ' is-warn' : '';

  const expWinText =
    expected_win_prob !== null && expected_win_prob !== undefined
      ? `${Number(expected_win_prob).toFixed(1)}%`
      : '—';

  const devSimHtml = state.devMode
    ? `
      <div class="dev-sim-bar">
        <span class="light-font">Dev Mode Simulator</span>
        <div class="dev-sim-fields">
          <label class="text-xs muted mono" for="dev-sim-acc">Acc %</label>
          <input type="number" id="dev-sim-acc" class="input mono" style="width:88px; padding:5px 8px;" min="50" max="100" step="0.1" value="${state.demoSimAcc}" />
          <label class="toggle-label">
            <input type="checkbox" id="dev-sim-passed" ${state.demoSimPassed ? 'checked' : ''} />
            <span>Passed</span>
          </label>
          <button type="button" class="btn btn-secondary btn-sm" id="btn-dev-sim">
            Simulate Lazer Score
          </button>
        </div>
      </div>
    `
    : '';

  main.innerHTML = `
    <article>
      <div class="match-top">
        <div class="match-identity">
          ${renderMapThumb(map, 'match-cover')}
          <div style="min-width:0;">
            <div class="match-badges">
              <span class="tag tag-neutral">${esc(modeLabel)}</span>
              ${keyTag(match.keys)}
              <span class="tag">${fmtRate(match.rate)}</span>
              ${map && map.dominant_skill ? `<span class="tag">${esc(map.dominant_skill)}</span>` : ''}
              ${map ? renderRankBadge(map.letter_rank) : ''}
              ${map ? `<span class="mono text-xs muted">${Math.round(map.rating)} ± ${Math.round(map.rd)}</span>` : ''}
            </div>
            <h1 class="match-title">${esc(title)}</h1>
            <p class="match-sub">
              ${esc(artist)}${version ? ` <span class="mono c-accent">[${esc(version)}]</span>` : ''}${creator ? ` · mapped by ${esc(creator)}` : ''}
            </p>
          </div>
        </div>

        <div class="match-timer-box">
          <div class="text-xs muted" style="text-transform:uppercase; letter-spacing:0.05em;">Time Left</div>
          <div class="match-timer${timerCls}" id="active-match-timer">${fmtTimer(remaining_sec)}</div>
          <div class="mono text-xs muted" style="margin-top:4px;">Target ≥ <strong class="c-win">${Number(match.target_acc).toFixed(1)}%</strong></div>
          ${
            match.accuracy !== null && match.accuracy !== undefined
              ? `<div class="mono text-xs c-warn" style="margin-top:2px;">Best: <strong>${Number(match.accuracy).toFixed(2)}%</strong></div>`
              : ''
          }
        </div>
      </div>

      <div class="telemetry-grid">
        <div class="telemetry-cell">
          <div class="telemetry-label">Rate</div>
          <div class="telemetry-val c-accent">${fmtRate(match.rate)}</div>
        </div>
        <div class="telemetry-cell">
          <div class="telemetry-label">OD</div>
          <div class="telemetry-val">${map ? Number(map.od).toFixed(1) : '—'}</div>
        </div>
        <div class="telemetry-cell">
          <div class="telemetry-label">BPM</div>
          <div class="telemetry-val">${map ? Math.round(map.bpm) : '—'}</div>
        </div>
        <div class="telemetry-cell">
          <div class="telemetry-label">Length</div>
          <div class="telemetry-val">${map ? fmtDuration(map.length_sec) : '—'}</div>
        </div>
        <div class="telemetry-cell">
          <div class="telemetry-label">LN %</div>
          <div class="telemetry-val">${map ? `${Math.round(Number(map.ln_ratio || 0) * 100)}%` : '—'}</div>
        </div>
        <div class="telemetry-cell">
          <div class="telemetry-label">Stars</div>
          <div class="telemetry-val">${map ? `${Number(map.stars).toFixed(2)}★` : '—'}</div>
        </div>
        <div class="telemetry-cell">
          <div class="telemetry-label">Exp. Win</div>
          <div class="telemetry-val">${expWinText}</div>
        </div>
      </div>

      <div class="match-links">
        <a href="osu://b/${beatmapId}" class="btn btn-accent">Open in osu!lazer</a>
        ${
          beatmapsetId
            ? `<a href="https://osu.direct/d/${beatmapsetId}" target="_blank" rel="noopener noreferrer" class="btn btn-secondary">Download .osz</a>`
            : ''
        }
        <a href="https://osu.ppy.sh/b/${beatmapId}" target="_blank" rel="noopener noreferrer" class="btn btn-ghost">osu! Page ↗</a>
      </div>

      <div class="match-controls">
        <div class="match-controls-left">
          <button type="button" class="btn btn-win" id="btn-check-score">Check Lazer Score</button>
          <label class="toggle-label" title="Poll osu! API v2 every 12 seconds for a new qualifying lazer play">
            <input type="checkbox" id="toggle-auto-poll" ${state.autoPollEnabled ? 'checked' : ''} />
            <span>Auto-detect (12s)</span>
            <span class="mono text-xs c-accent" id="auto-poll-status">${state.autoPollEnabled ? 'ON' : ''}</span>
          </label>
        </div>

        <div class="match-controls-right">
          ${
            state.resignArmed
              ? `<button type="button" class="btn btn-ghost btn-sm" id="btn-cancel-resign">Cancel</button>
                 <button type="button" class="btn btn-danger" id="btn-resign">${
                   match.accuracy !== null && match.accuracy !== undefined
                     ? `Confirm Resign (${Number(match.accuracy).toFixed(2)}%)`
                     : 'Confirm Resign'
                 }</button>`
              : `<button type="button" class="btn btn-danger" id="btn-resign">Resign</button>`
          }
        </div>
      </div>

      ${devSimHtml}
    </article>
  `;

  document.getElementById('btn-check-score').addEventListener('click', async (e) => {
    const btn = e.currentTarget;
    btn.disabled = true;
    btn.textContent = 'Checking…';
    await handleSubmitScore({});
    if (document.body.contains(btn)) {
      btn.disabled = false;
      btn.textContent = 'Check Lazer Score';
    }
  });

  document.getElementById('btn-resign').addEventListener('click', handleResign);
  const cancelResign = document.getElementById('btn-cancel-resign');
  if (cancelResign) {
    cancelResign.addEventListener('click', () => {
      state.resignArmed = false;
      renderActiveMatch(main);
    });
  }

  const autoToggle = document.getElementById('toggle-auto-poll');
  autoToggle.addEventListener('change', () => {
    state.autoPollEnabled = autoToggle.checked;
    const statusEl = document.getElementById('auto-poll-status');
    if (statusEl) statusEl.textContent = state.autoPollEnabled ? 'ON' : '';
    syncAutoPollInterval();
  });

  if (state.devMode) {
    const simAccInput = document.getElementById('dev-sim-acc');
    const simPassInput = document.getElementById('dev-sim-passed');
    simAccInput.addEventListener('input', () => {
      state.demoSimAcc = Number(simAccInput.value);
    });
    simPassInput.addEventListener('change', () => {
      state.demoSimPassed = simPassInput.checked;
    });
    document.getElementById('btn-dev-sim').addEventListener('click', async () => {
      const acc = Math.max(0, Math.min(100, Number(simAccInput.value) || 95.0));
      const passed = Boolean(simPassInput.checked);
      await handleSubmitScore({ demo_accuracy: acc, demo_passed: passed });
    });
  }

  let localRem = Number(state.ongoing.remaining_sec ?? 600);
  timerInterval = setInterval(async () => {
    localRem = Math.max(0, localRem - 1);
    if (state.ongoing) state.ongoing.remaining_sec = localRem;
    const el = document.getElementById('active-match-timer');
    if (el) {
      el.textContent = fmtTimer(localRem);
      el.classList.toggle('is-warn', localRem > 60 && localRem <= 120);
      el.classList.toggle('is-danger', localRem <= 60);
    }
    if (localRem === 0) {
      clearMatchIntervals();
      await refreshOngoingMatch();
      if (!state.ongoing) {
        showToast('Match timer expired.', 'info');
        await refreshSession();
        renderPlayView();
      }
    }
  }, 1000);

  syncAutoPollInterval();
}

function syncAutoPollInterval() {
  if (autoPollInterval) {
    clearInterval(autoPollInterval);
    autoPollInterval = null;
  }
  if (!state.autoPollEnabled || !state.ongoing) return;
  autoPollInterval = setInterval(() => {
    if (!state.ongoing || state.route !== 'play') {
      clearInterval(autoPollInterval);
      autoPollInterval = null;
      return;
    }
    handleSubmitScore({}, true);
  }, 12000);
}

function renderPostMatch(main) {
  const { match_row: m, map, rating_delta, new_rating } = state.lastResult;
  const isRanked = m.mode === 'RANKED';
  const deltaNum = Number(rating_delta);
  const hasDelta = isRanked && rating_delta !== null && rating_delta !== undefined && !Number.isNaN(deltaNum);
  const deltaColor = deltaNum > 0 ? 'c-win' : deltaNum < 0 ? 'c-loss' : 'muted';

  const title = map ? map.title : `Beatmap #${m.beatmap_id}`;
  const sub = map ? `${map.artist} [${map.version}]` : '';

  main.innerHTML = `
    <section>
      <div class="result-banner">
        <div class="match-identity">
          ${renderMapThumb(map, 'match-cover')}
          <div style="min-width:0;">
            <div class="match-badges">
              <span class="outcome-pill outcome-pill-lg outcome-${esc(m.result)}">${esc(m.result)}</span>
              <span class="tag">${esc(m.mode)}</span>
              ${keyTag(m.keys)}
              <span class="tag">${fmtRate(m.played_rate || m.rate)}</span>
              ${m.accuracy !== null && m.accuracy !== undefined ? `<span class="tag tag-neutral">${Number(m.accuracy).toFixed(2)}%</span>` : ''}
            </div>
            <h1 class="match-title">${esc(title)}</h1>
            <p class="match-sub">${esc(sub)}</p>
          </div>
        </div>

        <div class="text-right">
          ${
            hasDelta
              ? `
                <div class="text-xs muted" style="text-transform:uppercase; letter-spacing:0.05em;">Rating Change</div>
                <div class="delta-display ${deltaColor}">${fmtDelta(deltaNum)}</div>
                <div class="mono text-xs muted">New rating: <strong>${Math.round(Number(new_rating ?? m.rating_after ?? m.rating_before))}</strong></div>
              `
              : `
                <div class="text-xs muted" style="text-transform:uppercase; letter-spacing:0.05em;">Unrated Practice</div>
                <div class="delta-display muted">±0.0</div>
              `
          }
        </div>
      </div>

      <hr class="section-hr-subtle" />

      <div style="display:flex; flex-wrap:wrap; align-items:center; justify-content:space-between; gap:12px;">
        <div style="display:flex; flex-wrap:wrap; gap:10px;">
          <button type="button" class="btn btn-accent" id="btn-queue-again">
            ${isRanked ? `Queue Ranked Again (${state.keys}K)` : `Practice Again (${state.keys}K)`}
          </button>
          <button type="button" class="btn btn-secondary" id="btn-back-lobby">Back to Lobby</button>
        </div>
        ${
          state.user
            ? `<a href="#profile/${state.user.user_id}" class="link-underline light-font">View Profile &amp; History →</a>`
            : ''
        }
      </div>
    </section>
  `;

  document.getElementById('btn-queue-again').addEventListener('click', () => {
    if (isRanked) {
      handleQueueRanked();
    } else {
      handleQueuePractice();
    }
  });
  document.getElementById('btn-back-lobby').addEventListener('click', () => {
    state.lastResult = null;
    renderPlayView();
  });
}

// ============================================================================
// VIEW 2: LEADERBOARDS (QuaverPvM Entity Rows)
// ============================================================================
async function loadLeaderboardsView() {
  const main = document.getElementById('app-main');
  if (!main) return;
  main.innerHTML = `<div class="loading-state"><span class="spinner"></span><span>Loading ${state.keys}K leaderboards…</span></div>`;

  try {
    if (state.lbTab === 'players') {
      state.lbPlayers = await api.getUserLeaderboard(state.keys, state.lbPlayersAll);
    } else {
      state.lbMaps = await api.getMapLeaderboard(state.keys, 'All', '');
    }
    renderLeaderboardsView();
  } catch (err) {
    main.innerHTML = `<div class="empty-state c-loss">${esc(err.message)}</div>`;
  }
}

function sortArray(items, sort, getter) {
  const factor = sort.dir === 'asc' ? 1 : -1;
  return items.slice().sort((a, b) => {
    const va = getter(a, sort.key);
    const vb = getter(b, sort.key);
    if (typeof va === 'string' && typeof vb === 'string') {
      return va.localeCompare(vb) * factor;
    }
    return ((Number(va) || 0) - (Number(vb) || 0)) * factor;
  });
}

function renderLeaderboardsView() {
  const main = document.getElementById('app-main');
  if (!main) return;

  let listHtml = '';

  if (state.lbTab === 'players') {
    const rows = sortArray(state.lbPlayers || [], state.lbSort, (u, k) => {
      if (k === 'username') return u.username || '';
      if (k === 'matches_played') return u.matches_played;
      return u.rating;
    });

    listHtml =
      rows.length === 0
        ? `<div class="empty-state">No players found on the ${state.keys}K ladder yet.</div>`
        : `<div class="entity-list">
            ${rows
              .map((u, idx) => {
                const pos = u.global_rank || idx + 1;
                const losses = Math.max(0, u.matches_played - u.wins);
                return `
                  <div class="entity-row is-clickable" data-open-profile="${u.user_id}">
                    <span class="entity-rank">#${pos}</span>
                    <div class="entity-main">
                      ${renderAvatar(u, 'md')}
                      <div class="entity-text">
                        <span class="entity-title is-link">${esc(u.username)}</span>
                        <span class="entity-sub">${esc(u.country_code || '')} · ${fmtWinRate(u.wins, u.matches_played)} win rate</span>
                      </div>
                    </div>
                    <div class="entity-right">
                      <div class="entity-stats">
                        <div class="entity-stats-row">
                          <span class="entity-stats-left"><strong>${Math.round(u.rating)}</strong></span>
                          <span class="entity-stats-sep">±</span>
                          <span class="entity-stats-right">${Math.round(u.rd)}</span>
                        </div>
                        <div class="entity-stats-row">
                          <span class="entity-stats-left c-win">${u.wins}W</span>
                          <span class="entity-stats-sep">/</span>
                          <span class="entity-stats-right c-loss">${losses}L</span>
                        </div>
                      </div>
                      ${renderRankBadge(u.letter_rank, true)}
                    </div>
                  </div>
                `;
              })
              .join('')}
          </div>`;
  } else {
    const rows = sortArray(state.lbMaps || [], state.lbSort, (m, k) => {
      if (k === 'stars') return m.stars;
      if (k === 'matches_played') return m.matches_played;
      return m.rating;
    });

    listHtml =
      rows.length === 0
        ? `<div class="empty-state">No ${state.keys}K charts indexed yet.</div>`
        : `<div class="entity-list">
            ${rows
              .map((m, idx) => {
                const losses = Math.max(0, m.matches_played - m.wins);
                return `
                  <div class="entity-row">
                    <span class="entity-rank">#${idx + 1}</span>
                    <div class="entity-main">
                      <a href="osu://b/${m.beatmap_id}" title="Open in osu!lazer">${renderMapThumb(m)}</a>
                      <div class="entity-text">
                        <a href="https://osu.ppy.sh/b/${m.beatmap_id}" target="_blank" rel="noopener noreferrer" class="entity-title is-link">${esc(m.artist)} - ${esc(m.title)}</a>
                        <span class="entity-sub">${esc(m.version)} · ${fmtRate(m.rate)} · ${esc(m.dominant_skill)} · ${Number(m.stars).toFixed(2)}★</span>
                      </div>
                    </div>
                    <div class="entity-right">
                      <div class="entity-stats">
                        <div class="entity-stats-row">
                          <span class="entity-stats-left"><strong>${Math.round(m.rating)}</strong></span>
                          <span class="entity-stats-sep">±</span>
                          <span class="entity-stats-right">${Math.round(m.rd)}</span>
                        </div>
                        <div class="entity-stats-row">
                          <span class="entity-stats-left">${m.wins}W</span>
                          <span class="entity-stats-sep">/</span>
                          <span class="entity-stats-right">${losses}L</span>
                        </div>
                      </div>
                      ${renderRankBadge(m.letter_rank, true)}
                    </div>
                  </div>
                `;
              })
              .join('')}
          </div>`;
  }

  main.innerHTML = `
    <div class="page-title-row">
      <div>
        <h1 class="page-title">${state.keys}K Leaderboards</h1>
        <p class="page-subtitle">Select any player to inspect rating history and ranked match results.</p>
      </div>
      ${keyTag(state.keys)}
    </div>

    <div class="toolbar">
      <div class="segmented" role="tablist">
        <button type="button" class="${state.lbTab === 'players' ? 'is-active' : ''}" data-lb-tab="players">Users</button>
        <button type="button" class="${state.lbTab === 'maps' ? 'is-active' : ''}" data-lb-tab="maps">Maps</button>
      </div>

      ${
        state.lbTab === 'players'
          ? `
            <label class="toggle-label">
              <input type="checkbox" id="toggle-ranked-only" ${!state.lbPlayersAll ? 'checked' : ''} />
              <span>Ranked only (10+ matches)</span>
            </label>
          `
          : `<a href="#maps" class="link-underline light-font">Filter &amp; search all maps →</a>`
      }
    </div>

    ${listHtml}
  `;

  document.querySelectorAll('[data-lb-tab]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const next = btn.dataset.lbTab;
      if (state.lbTab !== next) {
        state.lbTab = next;
        state.lbSort = { key: 'rating', dir: 'desc' };
        loadLeaderboardsView();
      }
    });
  });

  const rankedOnly = document.getElementById('toggle-ranked-only');
  if (rankedOnly) {
    rankedOnly.addEventListener('change', () => {
      state.lbPlayersAll = !rankedOnly.checked;
      loadLeaderboardsView();
    });
  }

  document.querySelectorAll('[data-open-profile]').forEach((row) => {
    row.addEventListener('click', () => {
      navigate(`#profile/${row.dataset.openProfile}`);
    });
  });
}

// ============================================================================
// VIEW 3: MAPS (Filterable Chart Pool)
// ============================================================================
async function loadMapsView() {
  const main = document.getElementById('app-main');
  if (!main) return;

  const tbody = document.getElementById('maps-table-body');
  if (!tbody || Number(tbody.dataset.keys) !== state.keys) {
    renderMapsShell(main);
  }
  await fetchAndRenderMapsRows();
}

function renderMapsShell(main) {
  const skills = ['All', ...SKILL_DEFS.map((d) => d.label)];

  main.innerHTML = `
    <div class="page-title-row">
      <div>
        <h1 class="page-title">${state.keys}K Maps</h1>
        <p class="page-subtitle">Rated beatmap-rate combinations with direct osu!lazer and .osz links.</p>
      </div>
      ${keyTag(state.keys)}
    </div>

    <div class="toolbar">
      <div class="skill-chips" id="maps-skill-chips">
        ${skills
          .map(
            (sk) => `
          <button type="button" class="chip${state.mapsSkill === sk ? ' is-active' : ''}" data-map-skill="${sk}">${sk}</button>
        `
          )
          .join('')}
      </div>

      <input type="search" id="maps-search-input" class="input search-input" placeholder="Search title, artist, diff…" value="${esc(state.mapsQuery)}" />
    </div>

    <div class="table-scroll">
      <table class="data-table">
        <thead>
          <tr>
            <th style="width:48px;">Rank</th>
            <th class="is-sortable" style="width:94px;" data-maps-sort="rating">Rating</th>
            <th>Beatmap</th>
            <th class="text-right" style="width:54px;">Rate</th>
            <th style="width:92px;">Skill</th>
            <th class="text-right is-sortable" style="width:58px;" data-maps-sort="stars">Stars</th>
            <th class="text-right is-sortable" style="width:48px;" data-maps-sort="bpm">BPM</th>
            <th class="text-right" style="width:40px;">OD</th>
            <th class="text-right is-sortable" style="width:46px;" data-maps-sort="ln_ratio">LN%</th>
            <th class="text-right" style="width:96px;">Links</th>
          </tr>
        </thead>
        <tbody id="maps-table-body" data-keys="${state.keys}">
          <tr><td colspan="10" class="text-center muted" style="padding:28px;">Loading charts…</td></tr>
        </tbody>
      </table>
    </div>
  `;

  document.querySelectorAll('[data-map-skill]').forEach((btn) => {
    btn.addEventListener('click', () => {
      state.mapsSkill = btn.dataset.mapSkill;
      document.querySelectorAll('[data-map-skill]').forEach((b) =>
        b.classList.toggle('is-active', b.dataset.mapSkill === state.mapsSkill)
      );
      fetchAndRenderMapsRows();
    });
  });

  const searchInput = document.getElementById('maps-search-input');
  searchInput.addEventListener('input', () => {
    state.mapsQuery = searchInput.value;
    clearTimeout(mapsSearchTimer);
    mapsSearchTimer = setTimeout(fetchAndRenderMapsRows, 200);
  });

  document.querySelectorAll('[data-maps-sort]').forEach((th) => {
    th.addEventListener('click', () => {
      const key = th.dataset.mapsSort;
      if (state.mapsSort.key === key) {
        state.mapsSort.dir = state.mapsSort.dir === 'desc' ? 'asc' : 'desc';
      } else {
        state.mapsSort = { key, dir: 'desc' };
      }
      renderMapsRowsOnly();
    });
  });
}

async function fetchAndRenderMapsRows() {
  const tbody = document.getElementById('maps-table-body');
  if (!tbody) return;
  try {
    state.mapsList = await api.getMapLeaderboard(state.keys, state.mapsSkill, state.mapsQuery.trim());
    renderMapsRowsOnly();
  } catch (err) {
    tbody.innerHTML = `<tr><td colspan="10" class="text-center c-loss" style="padding:24px;">${esc(err.message)}</td></tr>`;
  }
}

function renderMapsRowsOnly() {
  const tbody = document.getElementById('maps-table-body');
  if (!tbody) return;

  document.querySelectorAll('[data-maps-sort]').forEach((th) => {
    th.classList.toggle('is-sorted', th.dataset.mapsSort === state.mapsSort.key);
  });

  const sorted = sortArray(state.mapsList || [], state.mapsSort, (m, k) => m[k]);
  if (sorted.length === 0) {
    tbody.innerHTML = `<tr><td colspan="10" class="text-center muted" style="padding:28px;">No ${state.keys}K beatmaps match your filter.</td></tr>`;
    return;
  }

  tbody.innerHTML = sorted
    .map(
      (m) => `
      <tr>
        <td class="nowrap">${renderRankBadge(m.letter_rank)}</td>
        <td class="mono nowrap">
          <strong>${Math.round(m.rating)}</strong>
          <span class="dim text-xs">±${Math.round(m.rd)}</span>
        </td>
        <td>
          <span class="map-cell-title">${esc(m.title)}</span>
          <span class="map-cell-sub">${esc(m.artist)} · [${esc(m.version)}]</span>
        </td>
        <td class="mono text-right nowrap">${fmtRate(m.rate)}</td>
        <td class="nowrap"><span class="tag">${esc(m.dominant_skill)}</span></td>
        <td class="mono text-right nowrap">${Number(m.stars).toFixed(2)}★</td>
        <td class="mono text-right nowrap">${Math.round(m.bpm)}</td>
        <td class="mono text-right nowrap">${Number(m.od).toFixed(1)}</td>
        <td class="mono text-right nowrap">${Math.round(Number(m.ln_ratio || 0) * 100)}%</td>
        <td class="text-right nowrap">
          <div class="row-links">
            <a href="osu://b/${m.beatmap_id}" class="link-pill" title="Open in osu!lazer">lazer</a>
            <a href="https://osu.direct/d/${m.beatmapset_id}" target="_blank" rel="noopener noreferrer" class="link-pill" title="Download .osz">.osz</a>
            <a href="https://osu.ppy.sh/b/${m.beatmap_id}" target="_blank" rel="noopener noreferrer" class="link-pill" title="osu! page">web</a>
          </div>
        </td>
      </tr>
    `
    )
    .join('');
}

// ============================================================================
// VIEW 4: PROFILE (Uniform header badges, full-width Rating Plot, Ranked-Only Matches)
// ============================================================================
async function loadProfileView() {
  const main = document.getElementById('app-main');
  if (!main) return;

  const targetId = state.profileUserId || (state.user && state.user.user_id);
  if (!targetId) {
    main.innerHTML = `
      <div class="empty-state">
        <h2 style="margin:0; color:#fff;">Sign in to view your Profile</h2>
        <p class="light-font" style="margin:0;">Log in via osu! or Demo Mode, or pick any player from Leaderboards.</p>
        <div style="display:flex; gap:10px; margin-top:8px;">
          <a href="#play" class="btn btn-accent">Go to Play</a>
          <a href="#leaderboards" class="btn btn-secondary">Leaderboards</a>
        </div>
      </div>
    `;
    return;
  }

  main.innerHTML = `<div class="loading-state"><span class="spinner"></span><span>Loading player profile…</span></div>`;

  try {
    state.profileData = await api.getUserProfile(targetId, state.keys);
    renderProfileView();
  } catch (err) {
    main.innerHTML = `<div class="empty-state c-loss">${esc(err.message)}</div>`;
  }
}

function renderProfileView() {
  const main = document.getElementById('app-main');
  if (!main || !state.profileData) return;

  const { user, ladder, history, matches } = state.profileData;
  const rating = ladder ? Math.round(ladder.rating) : 1500;
  const rd = ladder ? Math.round(ladder.rd) : 150;
  const wins = ladder ? ladder.wins : 0;
  const played = ladder ? ladder.matches_played : 0;
  const losses = Math.max(0, played - wins);
  const rank = ladder ? ladder.letter_rank : 'Z';

  // Ranked completed matches only
  const matchList = (Array.isArray(matches) ? matches : []).filter(
    ({ match: m }) => m && m.mode === 'RANKED' && m.result !== 'ONGOING'
  );

  const matchRowsHtml =
    matchList.length === 0
      ? `<tr><td colspan="7" class="text-center muted" style="padding:28px;">No ranked matches played yet.</td></tr>`
      : matchList
          .map(({ match: m, map }) => {
            const title = map ? map.title : `Beatmap #${m.beatmap_id}`;
            const sub = map ? `${map.artist} [${map.version}]` : '';
            const delta =
              m.rating_after !== null && m.rating_after !== undefined
                ? m.rating_after - m.rating_before
                : null;
            const deltaCls = delta > 0 ? 'c-win' : delta < 0 ? 'c-loss' : 'muted';
            return `
              <tr>
                <td class="nowrap">
                  <span class="outcome-pill outcome-${esc(m.result)}">${esc(m.result)}</span>
                </td>
                <td class="nowrap">${keyTag(m.keys)}</td>
                <td>
                  <span class="map-cell-title">${esc(title)}</span>
                  <span class="map-cell-sub">${esc(sub)}</span>
                </td>
                <td class="mono text-right nowrap">${fmtRate(m.played_rate || m.rate)}</td>
                <td class="mono text-right nowrap">${m.accuracy !== null && m.accuracy !== undefined ? `${Number(m.accuracy).toFixed(2)}%` : '—'}</td>
                <td class="mono text-right nowrap ${deltaCls}">${delta !== null ? fmtDelta(delta) : '—'}</td>
                <td class="mono text-right nowrap muted text-xs">${fmtDateRelative(m.completed_at || m.created_at)}</td>
              </tr>
            `;
          })
          .join('');

  main.innerHTML = `
    <section class="profile-header">
      <div class="profile-identity">
        ${renderAvatar(user, 'md')}
        <div>
          <div class="profile-name-row">
            <h1 class="profile-name">${esc(user.username)}</h1>
            <div class="profile-meta-pills">
              ${user.country_code ? `<span class="tag tag-neutral">${esc(user.country_code)}</span>` : ''}
              ${keyTag(state.keys)}
              ${renderRankBadge(rank)}
            </div>
          </div>
          <div class="light-font mono" style="margin-top:5px;">
            ${ladder && ladder.global_rank ? `Global #${ladder.global_rank} in ${state.keys}K` : `Unranked provisional in ${state.keys}K`}
            · osu! ID ${user.user_id}
          </div>
        </div>
      </div>

      <div class="profile-metrics">
        <div class="metric-item">
          <span class="metric-label">Rating</span>
          <span class="metric-val">${rating} <span class="muted text-xs">±${rd}</span></span>
        </div>
        <div class="metric-item">
          <span class="metric-label">Record</span>
          <span class="metric-val"><span class="c-win">${wins}W</span> / <span class="c-loss">${losses}L</span></span>
        </div>
        <div class="metric-item">
          <span class="metric-label">Win Rate</span>
          <span class="metric-val">${fmtWinRate(wins, played)}</span>
        </div>
      </div>
    </section>

    <hr class="section-hr" />

    <section>
      <h2 class="section-heading">
        <span>Rating Plot (${state.keys}K)</span>
        <span class="mono light-font">${(history || []).length} matches</span>
      </h2>
      ${renderRatingHistoryChart(history, { keys: state.keys, rank })}
    </section>

    <hr class="section-hr" />

    <section>
      <h2 class="section-heading">
        <span>Recent Matches</span>
        <span class="mono light-font">Last ${matchList.length} ranked</span>
      </h2>
      <div class="table-scroll">
        <table class="data-table">
          <thead>
            <tr>
              <th style="width:94px;">Outcome</th>
              <th style="width:60px;">Keys</th>
              <th>Beatmap</th>
              <th class="text-right" style="width:72px;">Rate</th>
              <th class="text-right" style="width:84px;">Acc</th>
              <th class="text-right" style="width:80px;">Delta</th>
              <th class="text-right" style="width:90px;">When</th>
            </tr>
          </thead>
          <tbody>${matchRowsHtml}</tbody>
        </table>
      </div>
    </section>
  `;
}

// ============================================================================
// VIEW 5: GUIDE (QuaverPvM FAQ style)
// ============================================================================
function renderGuideView() {
  const main = document.getElementById('app-main');
  if (!main) return;

  const tiers = [
    ['X', '2400+'],
    ['U', '2100+'],
    ['SS', '1800+'],
    ['S+', '1600+'],
    ['S', '1400+'],
    ['S-', '1200+'],
    ['A+', '1100+'],
    ['A', '1000+'],
    ['A-', '900+'],
    ['B+', '800+'],
    ['B', '700+'],
    ['B-', '650+'],
    ['C+', '600+'],
    ['C', '575+'],
    ['C-', '550+'],
    ['D+', '525+'],
    ['D', '500+'],
    ['Z', '<10'],
  ];

  const allowedMods = ['DT', 'NC', 'HT', 'DC', 'MR', 'CS', 'HR', 'SD', 'PF', 'HD', 'FI', 'FL', 'CO', 'MU'];
  const bannedMods = ['CL (Classic/Stable)', 'NF', 'EZ', 'HO (Hold Off)', 'NR (No Release)', 'DA (Diff Adjust)', 'RD (Random)'];

  main.innerHTML = `
    <div class="page-title-row">
      <div>
        <h1 class="page-title">Guide &amp; Rules</h1>
        <p class="page-subtitle">How osuPvM works, allowed osu!lazer mods, and rating tiers.</p>
      </div>
    </div>

    <article class="faq-entry">
      <h2>1. How does playing work?</h2>
      <p>Sign in with osu! OAuth2, draw a beatmap and rate pair, open the chart in <strong>osu!lazer</strong> via <code>osu://b/</code>, and finish the play within the <strong>10:00 timer</strong>.</p>
      <p>No desktop companion app is required. When you click <em>Check Lazer Score</em> (or enable 12s auto-detect), the server verifies your play directly through osu! API v2.</p>
    </article>

    <hr class="section-hr-subtle" />

    <article class="faq-entry">
      <h2>2. Which mods are allowed?</h2>
      <p>Custom playback rates use osu!lazer's <code>speed_change</code> setting on DT/NC/HT/DC. Playing faster than the assigned rate is allowed; playing slower is rejected.</p>
      <div class="light-font" style="margin-top:8px;">Allowed</div>
      <div class="mod-list">
        ${allowedMods.map((m) => `<span class="tag mod-tag-ok">${m}</span>`).join('')}
      </div>
      <div class="light-font">Rejected</div>
      <div class="mod-list" style="margin-bottom:0;">
        ${bannedMods.map((m) => `<span class="tag mod-tag-ban">${m}</span>`).join('')}
      </div>
    </article>

    <hr class="section-hr-subtle" />

    <article class="faq-entry">
      <h2>3. Ranked vs. Practice</h2>
      <p>In <strong>Ranked</strong>, both player and map ratings update using continuous Glicko-2+ centered at <strong>95.0%</strong> accuracy: higher accuracy earns a stronger win, while a passing near-miss below 95.0% softens the rating loss compared to failing or resigning.</p>
      <p>In <strong>Practice</strong>, ratings never change. Pick any skillset (or <code>All</code>) and a target accuracy slider between <code>92%</code> and <code>99%</code>; the matchmaker automatically scales chart difficulty to match the chosen accuracy goal.</p>
    </article>

    <hr class="section-hr-subtle" />

    <article class="faq-entry">
      <h2>4. What does my letter rank mean?</h2>
      <p>4K and 7K ratings are tracked independently. Players are provisional (<code>Z</code>) until completing 10 ranked matches (5 for maps).</p>
      <div class="tiers-row">
        ${tiers
          .map(
            ([label, min]) => `
          <div class="tier-item">
            ${renderRankBadge(label)}
            <span class="mono text-xs muted">${min}</span>
          </div>
        `
          )
          .join('')}
      </div>
    </article>
  `;
}

// ============================================================================
// Bootstrap
// ============================================================================
async function init() {
  updateHeaderKeymode();

  document.querySelectorAll('[data-keys-btn]').forEach((btn) => {
    btn.addEventListener('click', () => setKeys(Number(btn.dataset.keysBtn)));
  });

  const params = new URLSearchParams(window.location.search);
  const authErr = params.get('auth_error');
  if (authErr) {
    const messages = {
      missing_code: 'osu! OAuth login was cancelled or missing an authorization code.',
      invalid_state: 'OAuth CSRF state mismatch. Please try logging in again.',
      token_exchange: 'Failed to exchange osu! OAuth token. Check server credentials.',
      profile_fetch: 'Failed to fetch your osu!mania profile from osu! API v2.',
      db_error: 'Could not save user account. Please try again.',
    };
    setBanner(messages[authErr] || `Authentication error: ${authErr}`, 'error');
    window.history.replaceState({}, '', window.location.pathname + window.location.hash);
  }

  window.addEventListener('hashchange', handleRouteChange);

  await refreshSession();
  await handleRouteChange();
}

init();
