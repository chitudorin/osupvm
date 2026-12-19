import * as api from './api.js';
import {
  SKILL_DEFS,
  findWeakestSkill,
  renderColumnBreakdown,
  renderHitErrorHistogram,
  renderRatingHistoryChart,
  renderSkillOffsets,
} from './charts.js';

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
  lastResult: null, // { match_row, map, rating_delta, new_rating, analysis, analysisStatus, mode }
  autoPollEnabled: false,
  resignArmed: false,
  demoSimAcc: 96.2,
  demoSimPassed: true,

  // Practice controls
  practice: {
    skill: 'Weakest',
    target_acc: 95.0,
    rating_offset: 0,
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
  profileLoading: false,

  // Active drawer
  drawerMatchId: null,
};

let timerInterval = null;
let autoPollInterval = null;
let analysisPollInterval = null;
let drawerPollInterval = null;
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

function rankClass(rank) {
  const r = String(rank || 'Z')
    .replaceAll('+', 'plus')
    .replaceAll('-', 'minus');
  return `rank-badge rank-${r}`;
}

function renderRankBadge(rank, large = false) {
  const r = rank || 'Z';
  return `<span class="${rankClass(r)}${large ? ' rank-lg' : ''}" title="${r === 'Z' ? 'Unranked (provisional)' : `Rank ${r}`}">${esc(r)}</span>`;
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
  const el = document.createElement('div');
  el.className = `toast is-${type}`;
  el.textContent = message;
  region.appendChild(el);
  setTimeout(() => {
    el.remove();
  }, 4200);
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

function clearAnalysisPoll() {
  if (analysisPollInterval) {
    clearInterval(analysisPollInterval);
    analysisPollInterval = null;
  }
}

function clearDrawerPoll() {
  if (drawerPollInterval) {
    clearInterval(drawerPollInterval);
    drawerPollInterval = null;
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

  clearAnalysisPoll();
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
        <span>${esc(state.user.username)}</span>
        ${renderRankBadge(rank)}
        <span class="mono text-xs muted">${rating}</span>
      </a>
      <button type="button" class="btn btn-ghost btn-sm" id="btn-logout">Logout</button>
    `;
    const btn = document.getElementById('btn-logout');
    if (btn) btn.addEventListener('click', handleLogout);
    return;
  }

  const oauthHref = state.oauthConfigured ? '/api/auth/osu' : '#play';
  const demoBtn = state.devMode
    ? `<button type="button" class="btn btn-secondary btn-sm" id="btn-header-demo">Demo Login</button>`
    : '';
  host.innerHTML = `
    ${demoBtn}
    <a href="${oauthHref}" class="btn btn-primary btn-sm" id="btn-header-osu">Login with osu!</a>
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
    clearAnalysisPoll();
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
    // Fetch ongoing immediately to get server-computed expected_win_prob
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
      rating_offset: state.practice.rating_offset,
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
    const analysis = res.analysis || null;
    state.lastResult = {
      match_row: matchRow,
      map: res.map || (state.ongoing && state.ongoing.map) || null,
      rating_delta: res.rating_delta,
      new_rating: res.new_rating,
      message: res.message,
      analysis,
      analysisStatus: analysis ? 'ready' : matchRow && matchRow.score_id ? 'queued' : 'unavailable',
    };

    state.ongoing = null;
    await refreshSession();

    const outcome = matchRow ? matchRow.result : 'DONE';
    showToast(
      res.message || `Match settled: ${outcome}`,
      outcome === 'WIN' ? 'success' : 'info'
    );
    renderPlayView();

    // If real replay analysis is queued in background, poll gently
    if (state.lastResult.analysisStatus === 'queued' && matchRow) {
      startPostMatchAnalysisPoll(matchRow.match_id);
    }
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
    const analysis = res.analysis || null;
    state.lastResult = {
      match_row: matchRow,
      map: res.map || (state.ongoing && state.ongoing.map) || null,
      rating_delta: res.rating_delta,
      new_rating: res.new_rating,
      message: res.message || 'Match resigned.',
      analysis,
      analysisStatus: analysis ? 'ready' : matchRow && matchRow.score_id ? 'queued' : 'unavailable',
    };
    state.ongoing = null;
    await refreshSession();
    const outcome = matchRow ? matchRow.result : 'RESIGN';
    showToast(res.message || 'Match resigned.', outcome === 'WIN' ? 'success' : 'info');
    renderPlayView();

    if (state.lastResult.analysisStatus === 'queued' && matchRow) {
      startPostMatchAnalysisPoll(matchRow.match_id);
    }
  } catch (err) {
    state.resignArmed = false;
    showToast(err.message, 'error');
    renderPlayView();
  }
}

function startPostMatchAnalysisPoll(matchId) {
  clearAnalysisPoll();
  let attempts = 0;
  analysisPollInterval = setInterval(async () => {
    attempts += 1;
    if (attempts > 25 || !state.lastResult || !state.lastResult.match_row || state.lastResult.match_row.match_id !== matchId) {
      clearAnalysisPoll();
      return;
    }
    try {
      const res = await api.getMatchAnalysis(matchId);
      if (res.status === 'ready' && res.analysis) {
        state.lastResult.analysis = res.analysis;
        state.lastResult.analysisStatus = 'ready';
        clearAnalysisPoll();
        if (state.route === 'play') renderPlayView();
      } else if (res.status === 'unavailable') {
        state.lastResult.analysisStatus = 'unavailable';
        clearAnalysisPoll();
        if (state.route === 'play') renderPlayView();
      }
    } catch {
      // keep polling quietly
    }
  }, 4000);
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
// VIEW 1: PLAY (Logged Out / Lobby / Active Match / Post-Match UR Diagnosis)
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
    analyzed_replays: 0,
  };

  const demoSection = state.devMode
    ? `
      <div class="demo-login-box">
        <div class="eyebrow c-amber">Local Dev Mode · Instant Sandbox</div>
        <p class="text-sm muted" style="margin: 6px 0 0;">
          Sign in with any username to test Ranked &amp; Practice queues, Glicko-2+ updates, and simulated Replay UR diagnosis.
        </p>
        <form class="demo-form" id="demo-login-form">
          <input type="text" id="demo-username-input" class="input" placeholder="Username (e.g. LazerPlayer)" value="LazerPlayer" maxlength="24" required />
          <button type="submit" class="btn btn-secondary">Demo Login</button>
        </form>
      </div>
    `
    : '';

  main.innerHTML = `
    <section class="hero-grid">
      <div>
        <div class="eyebrow" style="margin-bottom: 12px;">osu!mania · 4K &amp; 7K · Strictly osu!lazer</div>
        <h1 class="hero-title">Clientless 4K &amp; 7K Player vs. Map for osu!lazer</h1>
        <p class="hero-lead">
          Queue against rated beatmap-rate challenges, play directly in osu!lazer with custom rate mods,
          and get continuous Glicko-2+ ratings plus server-side replay Unstable Rate diagnosis after every play.
        </p>
        <div class="hero-actions">
          <a href="${state.oauthConfigured ? '/api/auth/osu' : '#play'}" class="btn btn-primary btn-lg" id="hero-osu-login">
            Login with osu!
          </a>
          <a href="#leaderboards" class="btn btn-secondary btn-lg">Browse Leaderboards</a>
          <a href="#guide" class="btn btn-ghost btn-lg">Read Rules</a>
        </div>
        ${demoSection}
      </div>

      <div class="card">
        <div class="panel-heading">
          <span>Match Specification</span>
          ${keyTag(state.keys)}
        </div>
        <p class="text-sm muted" style="margin: 0 0 14px;">
          Zero custom clients, zero desktop helpers, zero Classic (osu!stable) scores. Verified straight from osu! API v2.
        </p>
        <div class="spec-list" style="grid-template-columns: repeat(2, minmax(0, 1fr));">
          <div class="spec-item">
            <strong>95.0%</strong>
            <span>Ranked target acc</span>
          </div>
          <div class="spec-item">
            <strong>10:00</strong>
            <span>Match window</span>
          </div>
        </div>
        <div class="spec-list" style="grid-template-columns: repeat(2, minmax(0, 1fr)); margin-top: 0; border-top: 0;">
          <div class="spec-item">
            <strong>0.75x – 1.50x</strong>
            <span>Custom lazer rates</span>
          </div>
          <div class="spec-item">
            <strong>6 Skillsets</strong>
            <span>Stream · Jack · Tech · LN</span>
          </div>
        </div>
      </div>
    </section>

    <section class="stats-strip" aria-label="Live ladder statistics">
      <div class="stat-cell">
        <div class="stat-label">Players</div>
        <div class="stat-value">${Number(s.total_users || 0).toLocaleString()}</div>
      </div>
      <div class="stat-cell">
        <div class="stat-label">Active 24h</div>
        <div class="stat-value c-emerald">${Number(s.active_24h_users || 0).toLocaleString()}</div>
      </div>
      <div class="stat-cell">
        <div class="stat-label">4K Charts</div>
        <div class="stat-value c-cyan">${Number(s.total_maps_4k || 0).toLocaleString()}</div>
      </div>
      <div class="stat-cell">
        <div class="stat-label">7K Charts</div>
        <div class="stat-value c-amber">${Number(s.total_maps_7k || 0).toLocaleString()}</div>
      </div>
      <div class="stat-cell">
        <div class="stat-label">Matches</div>
        <div class="stat-value">${Number(s.total_matches || 0).toLocaleString()}</div>
      </div>
      <div class="stat-cell">
        <div class="stat-label">UR Replays</div>
        <div class="stat-value">${Number(s.analyzed_replays || 0).toLocaleString()}</div>
      </div>
    </section>

    <section class="steps-grid" aria-label="How osuPvM works">
      <div class="step-card">
        <div class="step-num">01 / QUEUE</div>
        <h3>Draw a Rated Chart &amp; Rate</h3>
        <p>Matchmaking selects a 4K or 7K beatmap at a specific osu!lazer rate matched to your Glicko-2 rating and 6-axis skillset vector.</p>
      </div>
      <div class="step-card">
        <div class="step-num">02 / PLAY IN LAZER</div>
        <h3>Open Direct &amp; Beat Target Acc</h3>
        <p>Launch the beatmap via <code>osu://b/</code>, apply the required rate (DT/HT custom speed) in osu!lazer, and clear the target accuracy within 10 minutes.</p>
      </div>
      <div class="step-card">
        <div class="step-num">03 / DIAGNOSE</div>
        <h3>Continuous Rating + UR Breakdown</h3>
        <p>Both player and chart ratings update via continuous Glicko-2+, while the server parses your <code>.osr</code> replay for hit-error histograms, lane UR, and weak 10s sections.</p>
      </div>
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
      showToast('OSU_CLIENT_ID / OSU_CLIENT_SECRET are not set. Use Demo Login in DEV_MODE.', 'info');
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
  const weakest = findWeakestSkill(lad && lad.skills);

  const skillOptions = [
    { value: 'Weakest', label: `Weakest (${weakest.label})` },
    { value: 'All', label: 'All' },
    { value: 'Stream', label: 'Stream' },
    { value: 'Chordstream', label: 'Chordstream' },
    { value: 'Jack', label: 'Jack' },
    { value: 'Tech', label: 'Tech' },
    { value: 'LN', label: 'LN' },
    { value: 'Stamina', label: 'Stamina' },
  ];

  const offsetVal = Number(state.practice.rating_offset);
  const offsetLabel =
    offsetVal < -50
      ? `${offsetVal} (Chill)`
      : offsetVal > 50
        ? `+${offsetVal} (Push)`
        : `${offsetVal > 0 ? '+' : ''}${offsetVal} (Even)`;

  main.innerHTML = `
    <section class="player-status-bar">
      <div class="status-identity">
        ${renderAvatar(state.user, 'md')}
        <div>
          <div style="display:flex; align-items:center; gap:8px; flex-wrap:wrap;">
            <strong style="font-size:1.1rem;">${esc(state.user.username)}</strong>
            ${keyTag(state.keys)}
            ${renderRankBadge(rank)}
          </div>
          <div class="text-xs muted mono" style="margin-top:3px;">
            ${lad && lad.global_rank ? `Global #${lad.global_rank}` : 'Provisional ladder'} · <a href="#profile/${state.user.user_id}" class="c-accent">View full profile →</a>
          </div>
        </div>
      </div>

      <div class="status-metrics">
        <div class="metric-item">
          <span class="metric-label">Rating</span>
          <span class="metric-val">${rating} <span class="muted text-xs">±${rd}</span></span>
        </div>
        <div class="metric-item">
          <span class="metric-label">Record</span>
          <span class="metric-val">
            <span class="c-emerald">${wins}W</span>
            <span class="dim"> / </span>
            <span class="c-coral">${losses}L</span>
            <span class="muted text-xs"> (${fmtWinRate(wins, played)})</span>
          </span>
        </div>
        <div class="metric-item">
          <span class="metric-label">Weakest Skill</span>
          <span class="metric-val">
            <span class="tag tag-loss">${esc(weakest.label)} ${weakest.value >= 0 ? '+' : ''}${Math.round(weakest.value)}</span>
          </span>
        </div>
      </div>
    </section>

    <section class="queue-grid">
      <div class="card queue-card">
        <div>
          <div class="eyebrow c-accent" style="margin-bottom:6px;">Competitive Ladder</div>
          <div class="panel-heading">
            <span>Ranked Queue</span>
            ${keyTag(state.keys)}
          </div>
          <p class="text-sm muted" style="margin:0;">
            Face a beatmap-rate calibrated to your ${state.keys}K rating. Continuous Glicko-2+ rewards accuracy margin above or below 95.0% and updates your 6-axis skillset offsets.
          </p>
          <div class="spec-list">
            <div class="spec-item">
              <strong>95.0%</strong>
              <span>Target acc</span>
            </div>
            <div class="spec-item">
              <strong>10:00</strong>
              <span>Match timer</span>
            </div>
            <div class="spec-item">
              <strong>Glicko-2+</strong>
              <span>Continuous acc</span>
            </div>
          </div>
        </div>
        <div style="display:flex; align-items:center; justify-content:space-between; gap:12px; flex-wrap:wrap;">
          <span class="text-xs muted mono">Strictly osu!lazer · No CL / NF / EZ / HO</span>
          <button type="button" class="btn btn-accent btn-lg" id="btn-queue-ranked">
            Queue Ranked (${state.keys}K)
          </button>
        </div>
      </div>

      <div class="card queue-card">
        <div>
          <div class="eyebrow muted" style="margin-bottom:6px;">Unranked · Zero Rating Risk</div>
          <div class="panel-heading">
            <span>Practice Queue</span>
            <span class="tag">Full UR Diagnosis</span>
          </div>
          <p class="text-sm muted" style="margin:0;">
            Target a specific pattern, adjust accuracy goals, or push above your rating without affecting ranked Glicko-2.
          </p>

          <div class="form-stack">
            <div class="field-group">
              <label>
                <span>Skill Focus</span>
                <span class="mono text-xs c-accent">${esc(state.practice.skill)}</span>
              </label>
              <div class="skill-chips" id="practice-skill-chips">
                ${skillOptions
                  .map(
                    (opt) => `
                  <button type="button" class="chip${state.practice.skill === opt.value ? ' is-active' : ''}" data-practice-skill="${esc(opt.value)}">
                    ${esc(opt.label)}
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

            <div class="field-group">
              <label for="practice-offset-slider">
                <span>Challenge Offset</span>
                <span class="mono" id="practice-offset-val">${esc(offsetLabel)}</span>
              </label>
              <input type="range" id="practice-offset-slider" class="range-input" min="-200" max="200" step="25" value="${state.practice.rating_offset}" />
              <div class="range-scale"><span>-200 Chill</span><span>0 Even</span><span>+200 Push</span></div>
            </div>
          </div>
        </div>

        <div style="display:flex; justify-content:flex-end;">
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

  const offSlider = document.getElementById('practice-offset-slider');
  const offVal = document.getElementById('practice-offset-val');
  offSlider.addEventListener('input', () => {
    const v = Number(offSlider.value);
    state.practice.rating_offset = v;
    offVal.textContent =
      v < -50 ? `${v} (Chill)` : v > 50 ? `+${v} (Push)` : `${v > 0 ? '+' : ''}${v} (Even)`;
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
    ? 'RANKED MATCH'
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
        <div>
          <span class="eyebrow c-amber">Dev Mode Simulator</span>
          <span class="text-xs muted" style="margin-left:8px;">Test match settlement &amp; synthetic replay UR locally</span>
        </div>
        <div class="dev-sim-fields">
          <label class="text-xs muted mono" for="dev-sim-acc">Acc %</label>
          <input type="number" id="dev-sim-acc" class="input input-mono" style="width:92px; padding:6px 8px;" min="50" max="100" step="0.1" value="${state.demoSimAcc}" />
          <label class="toggle-label" style="padding:5px 10px;">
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
    <article class="card match-card">
      <div class="match-top">
        <div style="min-width:0; flex:1;">
          <div class="match-badges">
            <span class="tag ${isRanked ? 'tag-neutral' : ''}">${esc(modeLabel)}</span>
            ${keyTag(match.keys)}
            <span class="tag tag-neutral">${fmtRate(match.rate)}</span>
            ${map && map.dominant_skill ? `<span class="tag">${esc(map.dominant_skill)}</span>` : ''}
            ${map ? renderRankBadge(map.letter_rank) : ''}
            ${map ? `<span class="mono text-xs muted">${Math.round(map.rating)} ±${Math.round(map.rd)}</span>` : ''}
          </div>
          <h1 class="match-title">${esc(title)}</h1>
          <p class="match-sub">
            ${esc(artist)}${version ? ` <span class="mono c-accent">[${esc(version)}]</span>` : ''}${creator ? ` <span class="dim">· mapped by ${esc(creator)}</span>` : ''}
          </p>
        </div>

        <div class="match-timer-box">
          <div class="eyebrow">Time Remaining</div>
          <div class="match-timer${timerCls}" id="active-match-timer">${fmtTimer(remaining_sec)}</div>
          <div class="mono text-xs muted" style="margin-top:4px;">Target ≥ <strong class="c-emerald">${Number(match.target_acc).toFixed(1)}%</strong></div>
          ${
            match.accuracy !== null && match.accuracy !== undefined
              ? `<div class="mono text-xs c-amber" style="margin-top:2px;">Best: <strong>${Number(match.accuracy).toFixed(2)}%</strong></div>`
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
        <a href="osu://b/${beatmapId}" class="btn btn-accent">
          Open in osu!lazer
        </a>
        ${
          beatmapsetId
            ? `<a href="https://osu.direct/d/${beatmapsetId}" target="_blank" rel="noopener noreferrer" class="btn btn-secondary">Download .osz</a>`
            : ''
        }
        <a href="https://osu.ppy.sh/b/${beatmapId}" target="_blank" rel="noopener noreferrer" class="btn btn-ghost">
          osu! Page ↗
        </a>
      </div>

      <div class="match-controls">
        <div class="match-controls-left">
          <button type="button" class="btn btn-emerald" id="btn-check-score">
            Check Lazer Score
          </button>
          <label class="toggle-label" title="Poll osu! API v2 every 12 seconds for a new qualifying lazer play">
            <input type="checkbox" id="toggle-auto-poll" ${state.autoPollEnabled ? 'checked' : ''} />
            <span>Auto-detect score (12s)</span>
            <span class="mono text-xs c-accent" id="auto-poll-status">${state.autoPollEnabled ? 'ON' : ''}</span>
          </label>
        </div>

        <div class="match-controls-right">
          ${
            state.resignArmed
              ? `<button type="button" class="btn btn-ghost btn-sm" id="btn-cancel-resign">Cancel</button>
                 <button type="button" class="btn btn-danger" id="btn-resign" title="Checks osu!lazer for your best passing score on this map and settles with continuous accuracy Elo">${
                   match.accuracy !== null && match.accuracy !== undefined
                     ? `Confirm Resign (Settle ${Number(match.accuracy).toFixed(2)}%)`
                     : 'Confirm Resign'
                 }</button>`
              : `<button type="button" class="btn btn-danger" id="btn-resign" title="Resign (automatically uses your best valid osu!lazer pass on this map for reduced near-miss Elo loss)">Resign</button>`
          }
        </div>
      </div>

      ${devSimHtml}
    </article>
  `;

  // Bind controls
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

  // Start live countdown timer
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
  const { match_row: m, map, rating_delta, new_rating, analysis, analysisStatus } = state.lastResult;
  const isWin = m.result === 'WIN';
  const isRanked = m.mode === 'RANKED';
  const deltaNum = Number(rating_delta);
  const hasDelta = isRanked && rating_delta !== null && rating_delta !== undefined && !Number.isNaN(deltaNum);
  const deltaColor = deltaNum > 0 ? 'c-emerald' : deltaNum < 0 ? 'c-coral' : 'muted';

  const title = map ? map.title : `Beatmap #${m.beatmap_id}`;
  const sub = map ? `${map.artist} [${map.version}]` : '';

  main.innerHTML = `
    <section class="card" style="margin-bottom: 20px;">
      <div class="result-banner">
        <div>
          <div style="display:flex; align-items:center; gap:8px; flex-wrap:wrap; margin-bottom:8px;">
            <span class="outcome-pill outcome-${esc(m.result)}">${esc(m.result)}</span>
            <span class="tag">${esc(m.mode)}</span>
            ${keyTag(m.keys)}
            <span class="tag tag-neutral">${fmtRate(m.played_rate || m.rate)}</span>
            ${m.accuracy !== null && m.accuracy !== undefined ? `<span class="tag ${isWin ? 'tag-win' : 'tag-loss'}">${Number(m.accuracy).toFixed(2)}% acc</span>` : ''}
          </div>
          <h1 class="section-title">${esc(title)}</h1>
          <p class="section-subtitle">${esc(sub)}</p>
        </div>

        <div class="text-right">
          ${
            hasDelta
              ? `
                <div class="eyebrow">Rating Change</div>
                <div class="delta-display ${deltaColor}">${fmtDelta(deltaNum)}</div>
                <div class="mono text-xs muted">New rating: <strong>${Math.round(Number(new_rating ?? m.rating_after ?? m.rating_before))}</strong></div>
              `
              : `
                <div class="eyebrow">Unrated Session</div>
                <div class="mono text-lg muted">±0.0</div>
              `
          }
        </div>
      </div>

      <div style="display:flex; flex-wrap:wrap; align-items:center; justify-content:space-between; gap:12px;">
        <div style="display:flex; flex-wrap:wrap; gap:10px;">
          <button type="button" class="btn btn-accent" id="btn-queue-again">
            ${isRanked ? `Queue Ranked Again (${m.keys}K)` : `Practice Again (${m.keys}K)`}
          </button>
          <button type="button" class="btn btn-secondary" id="btn-back-lobby">Back to Lobby</button>
        </div>
        ${
          state.user
            ? `<a href="#profile/${state.user.user_id}" class="btn btn-ghost btn-sm">View Profile &amp; History →</a>`
            : ''
        }
      </div>
    </section>

    <section class="card">
      <div class="panel-heading" style="margin-bottom: 16px;">
        <span>Replay UR Diagnosis</span>
        <span class="mono text-xs muted">Match #${m.match_id}</span>
      </div>
      ${renderReplayDiagnosisHtml(analysis, analysisStatus)}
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
    clearAnalysisPoll();
    state.lastResult = null;
    renderPlayView();
  });
}

// ============================================================================
// Reusable Replay UR Diagnosis Renderer (Post-Match & Drawer)
// ============================================================================
function renderReplayDiagnosisHtml(analysis, status = 'unavailable') {
  if (status === 'queued') {
    return `
      <div class="loading-state" style="padding: 32px 12px;">
        <span class="spinner" aria-hidden="true"></span>
        <span>Downloading &amp; analyzing osu!lazer <code>.osr</code> replay…</span>
        <span class="text-xs dim">The server processes replays in the background (~8s queue). This view updates automatically.</span>
      </div>
    `;
  }

  if (!analysis) {
    return `
      <div class="empty-state" style="padding: 28px 12px;">
        <span class="mono text-sm">Replay UR diagnosis unavailable for this match.</span>
        <span class="text-xs dim">Resigned/timed-out matches or plays without a stored osu!lazer replay have no hit-error data.</span>
      </div>
    `;
  }

  const ur = Number(analysis.unstable_rate || 0);
  const meanOff = Number(analysis.mean_offset_ms || 0);
  const offSign = meanOff >= 0 ? '+' : '';
  const offDir = Math.abs(meanOff) < 3 ? 'centered' : meanOff > 0 ? 'late' : 'early';
  const ma = Number(analysis.ma_ratio || 0);
  const earlyPct = Math.round(Number(analysis.early_ratio || 0) * 100);
  const latePct = Math.round(Number(analysis.late_ratio || 0) * 100);
  const j = analysis.judgements || { max: 0, great: 0, ok: 0, meh: 0, bad: 0, miss: 0 };

  const lnHtml = analysis.ln
    ? `
      <div class="ln-diag-strip">
        <span class="eyebrow c-accent" style="align-self:center;">LN Tails (${analysis.ln.total_lns})</span>
        <span class="mono">Release UR: <strong>${Number(analysis.ln.release_ur).toFixed(1)}</strong></span>
        <span class="mono">Mean Release: <strong>${analysis.ln.release_mean_offset_ms >= 0 ? '+' : ''}${Number(analysis.ln.release_mean_offset_ms).toFixed(1)}ms</strong></span>
        <span class="mono">Early Releases: <strong class="${analysis.ln.early_release_pct > 55 ? 'c-amber' : ''}">${Number(analysis.ln.early_release_pct).toFixed(1)}%</strong></span>
      </div>
    `
    : '';

  const weakSections = Array.isArray(analysis.weak_sections) ? analysis.weak_sections : [];
  const weakHtml =
    weakSections.length > 0
      ? `
        <div class="weak-sections-list">
          ${weakSections
            .map(
              (sec) => `
            <div class="weak-row">
              <span class="mono">${fmtDuration(sec.start_sec)}–${fmtDuration(sec.end_sec)}</span>
              <span class="tag">${esc(sec.pattern)}</span>
              <span class="mono text-xs muted">
                <strong class="${sec.accuracy < 92 ? 'c-coral' : ''}">${Number(sec.accuracy).toFixed(2)}%</strong>
                · ${Number(sec.ur).toFixed(1)} UR
                · ${sec.mean_offset_ms >= 0 ? '+' : ''}${Number(sec.mean_offset_ms).toFixed(1)}ms
              </span>
              <span class="mono text-xs ${sec.misses > 0 ? 'c-coral' : 'dim'}">${sec.misses} miss</span>
            </div>
          `
            )
            .join('')}
        </div>
      `
      : `<p class="text-sm dim" style="margin:0;">No major weak 10-second windows flagged.</p>`;

  const insights = Array.isArray(analysis.insights) ? analysis.insights : [];
  const insightsHtml =
    insights.length > 0
      ? `<ul class="insights-list">${insights.map((line) => `<li>${esc(line)}</li>`).join('')}</ul>`
      : `<p class="text-sm dim" style="margin:0;">No coaching notes generated.</p>`;

  return `
    <div class="ur-kpi-strip">
      <div class="ur-kpi">
        <div class="ur-kpi-label">Unstable Rate</div>
        <div class="ur-kpi-val c-accent">${ur.toFixed(1)}</div>
        <div class="ur-kpi-sub">lower is tighter</div>
      </div>
      <div class="ur-kpi">
        <div class="ur-kpi-label">Mean Offset</div>
        <div class="ur-kpi-val ${Math.abs(meanOff) >= 8 ? 'c-amber' : ''}">${offSign}${meanOff.toFixed(1)}ms</div>
        <div class="ur-kpi-sub">${offDir}</div>
      </div>
      <div class="ur-kpi">
        <div class="ur-kpi-label">MA Ratio</div>
        <div class="ur-kpi-val">${ma.toFixed(2)} : 1</div>
        <div class="ur-kpi-sub">MAX / 300</div>
      </div>
      <div class="ur-kpi">
        <div class="ur-kpi-label">Early / Late</div>
        <div class="ur-kpi-val"><span class="c-cyan">${earlyPct}%</span> / <span class="c-amber">${latePct}%</span></div>
        <div class="ur-kpi-sub">&lt;-2ms vs &gt;+2ms</div>
      </div>
      <div class="ur-kpi">
        <div class="ur-kpi-label">Sim. Accuracy</div>
        <div class="ur-kpi-val">${Number(analysis.simulated_accuracy || 0).toFixed(2)}%</div>
        <div class="ur-kpi-sub">${j.miss} misses</div>
      </div>
    </div>

    <div class="judgement-strip">
      <span class="judge-item"><span class="judge-dot" style="background:#22d3ee;"></span>MAX <strong>${j.max}</strong></span>
      <span class="judge-item"><span class="judge-dot" style="background:#f59e0b;"></span>300 <strong>${j.great}</strong></span>
      <span class="judge-item"><span class="judge-dot" style="background:#10b981;"></span>200 <strong>${j.ok}</strong></span>
      <span class="judge-item"><span class="judge-dot" style="background:#94a3b8;"></span>100 <strong>${j.meh}</strong></span>
      <span class="judge-item"><span class="judge-dot" style="background:#fb923c;"></span>50 <strong>${j.bad}</strong></span>
      <span class="judge-item"><span class="judge-dot" style="background:#ef4444;"></span>MISS <strong class="${j.miss > 0 ? 'c-coral' : ''}">${j.miss}</strong></span>
    </div>

    ${lnHtml}

    <div class="ur-grid-2">
      <div>
        <h3 class="ur-block-title">
          <span>Hit-Error Histogram</span>
          <span class="dim">-100ms to +100ms</span>
        </h3>
        ${renderHitErrorHistogram(analysis.histogram, meanOff, ur)}
      </div>
      <div>
        <h3 class="ur-block-title">
          <span>Per-Column &amp; Hand Breakdown</span>
          <span class="dim">${(analysis.columns || []).length} lanes</span>
        </h3>
        ${renderColumnBreakdown(analysis.columns, analysis.hands)}
      </div>
    </div>

    <div class="ur-grid-2" style="margin-bottom:0;">
      <div>
        <h3 class="ur-block-title"><span>Weakest 10s Sections</span></h3>
        ${weakHtml}
      </div>
      <div>
        <h3 class="ur-block-title"><span>Actionable Insights</span></h3>
        ${insightsHtml}
      </div>
    </div>
  `;
}

// ============================================================================
// Slide-Over Replay UR Diagnosis Drawer (from Profile matches)
// ============================================================================
async function openUrDrawer(matchId, metaTitle = '') {
  const backdrop = document.getElementById('ur-drawer-backdrop');
  const titleEl = document.getElementById('ur-drawer-title');
  const kickerEl = document.getElementById('ur-drawer-kicker');
  const bodyEl = document.getElementById('ur-drawer-body');
  if (!backdrop || !bodyEl) return;

  clearDrawerPoll();
  state.drawerMatchId = matchId;
  kickerEl.textContent = `REPLAY UR DIAGNOSIS · MATCH #${matchId}`;
  titleEl.textContent = metaTitle || `Match #${matchId}`;
  bodyEl.innerHTML = `
    <div class="loading-state">
      <span class="spinner" aria-hidden="true"></span>
      <span>Loading replay diagnosis…</span>
    </div>
  `;
  backdrop.hidden = false;

  const fetchAndShow = async () => {
    try {
      const res = await api.getMatchAnalysis(matchId);
      if (state.drawerMatchId !== matchId) return;
      bodyEl.innerHTML = renderReplayDiagnosisHtml(res.analysis, res.status);
      if (res.status === 'queued' && !drawerPollInterval) {
        drawerPollInterval = setInterval(fetchAndShow, 4000);
      } else if (res.status !== 'queued') {
        clearDrawerPoll();
      }
    } catch (err) {
      clearDrawerPoll();
      bodyEl.innerHTML = `<div class="empty-state c-coral">${esc(err.message)}</div>`;
    }
  };

  await fetchAndShow();
}

function closeUrDrawer() {
  clearDrawerPoll();
  state.drawerMatchId = null;
  const backdrop = document.getElementById('ur-drawer-backdrop');
  if (backdrop) backdrop.hidden = true;
}

// ============================================================================
// VIEW 2: LEADERBOARDS (Players / Maps)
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
    main.innerHTML = `<div class="card empty-state c-coral">${esc(err.message)}</div>`;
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

  const sortArrow = (k) =>
    state.lbSort.key === k ? (state.lbSort.dir === 'asc' ? ' ▲' : ' ▼') : '';
  const sortCls = (k) => `is-sortable${state.lbSort.key === k ? ' is-sorted' : ''}`;

  let tableHtml = '';

  if (state.lbTab === 'players') {
    const rows = sortArray(state.lbPlayers || [], state.lbSort, (u, k) => {
      if (k === 'username') return u.username || '';
      if (k === 'winrate') return u.matches_played ? u.wins / u.matches_played : 0;
      if (k === 'matches_played') return u.matches_played;
      return u.rating;
    });

    const bodyRows =
      rows.length === 0
        ? `<tr><td colspan="6" class="text-center muted" style="padding:32px;">No players found on the ${state.keys}K ladder yet.</td></tr>`
        : rows
            .map((u, idx) => {
              const rankPos = u.global_rank || idx + 1;
              const losses = Math.max(0, u.matches_played - u.wins);
              return `
                <tr class="is-clickable" data-open-profile="${u.user_id}">
                  <td class="mono muted">#${rankPos}</td>
                  <td>
                    <div style="display:flex; align-items:center; gap:10px;">
                      ${renderAvatar(u, 'sm')}
                      <strong>${esc(u.username)}</strong>
                      ${u.country_code ? `<span class="mono text-xs dim">${esc(u.country_code)}</span>` : ''}
                    </div>
                  </td>
                  <td>${renderRankBadge(u.letter_rank)}</td>
                  <td class="mono text-right">
                    <strong>${Math.round(u.rating)}</strong>
                    <span class="dim text-xs"> ±${Math.round(u.rd)}</span>
                  </td>
                  <td class="mono text-right">
                    <span class="c-emerald">${u.wins}</span>–<span class="c-coral">${losses}</span>
                  </td>
                  <td class="mono text-right">${fmtWinRate(u.wins, u.matches_played)}</td>
                </tr>
              `;
            })
            .join('');

    tableHtml = `
      <table class="data-table">
        <thead>
          <tr>
            <th style="width:68px;">#</th>
            <th class="${sortCls('username')}" data-lb-sort="username">Player${sortArrow('username')}</th>
            <th style="width:76px;">Rank</th>
            <th class="text-right ${sortCls('rating')}" data-lb-sort="rating">Rating${sortArrow('rating')}</th>
            <th class="text-right ${sortCls('matches_played')}" data-lb-sort="matches_played">W–L${sortArrow('matches_played')}</th>
            <th class="text-right ${sortCls('winrate')}" data-lb-sort="winrate">Win %${sortArrow('winrate')}</th>
          </tr>
        </thead>
        <tbody>${bodyRows}</tbody>
      </table>
    `;
  } else {
    const rows = sortArray(state.lbMaps || [], state.lbSort, (m, k) => {
      if (k === 'stars') return m.stars;
      if (k === 'bpm') return m.bpm;
      if (k === 'matches_played') return m.matches_played;
      if (k === 'winrate') return m.matches_played ? m.wins / m.matches_played : 0;
      return m.rating;
    });

    const bodyRows =
      rows.length === 0
        ? `<tr><td colspan="8" class="text-center muted" style="padding:32px;">No ${state.keys}K charts indexed yet.</td></tr>`
        : rows
            .map(
              (m, idx) => `
                <tr>
                  <td class="mono muted">#${idx + 1}</td>
                  <td>
                    <span class="map-cell-title">${esc(m.title)}</span>
                    <span class="map-cell-sub">${esc(m.artist)} · [${esc(m.version)}]</span>
                  </td>
                  <td class="mono">${fmtRate(m.rate)}</td>
                  <td><span class="tag">${esc(m.dominant_skill)}</span></td>
                  <td>${renderRankBadge(m.letter_rank)}</td>
                  <td class="mono text-right">
                    <strong>${Math.round(m.rating)}</strong>
                    <span class="dim text-xs"> ±${Math.round(m.rd)}</span>
                  </td>
                  <td class="mono text-right">${Number(m.stars).toFixed(2)}★</td>
                  <td class="mono text-right">${m.matches_played}</td>
                </tr>
              `
            )
            .join('');

    tableHtml = `
      <table class="data-table">
        <thead>
          <tr>
            <th style="width:62px;">#</th>
            <th>Beatmap</th>
            <th style="width:74px;">Rate</th>
            <th style="width:110px;">Skill</th>
            <th style="width:70px;">Rank</th>
            <th class="text-right ${sortCls('rating')}" data-lb-sort="rating">Rating${sortArrow('rating')}</th>
            <th class="text-right ${sortCls('stars')}" data-lb-sort="stars">Stars${sortArrow('stars')}</th>
            <th class="text-right ${sortCls('matches_played')}" data-lb-sort="matches_played">Plays${sortArrow('matches_played')}</th>
          </tr>
        </thead>
        <tbody>${bodyRows}</tbody>
      </table>
    `;
  }

  main.innerHTML = `
    <div class="section-header">
      <div>
        <h1 class="section-title">${state.keys}K Leaderboards</h1>
        <p class="section-subtitle">Click any player to inspect rating history, skillset profile, and replay UR reports.</p>
      </div>
      ${keyTag(state.keys)}
    </div>

    <div class="toolbar">
      <div class="segmented" role="tablist">
        <button type="button" class="${state.lbTab === 'players' ? 'is-active' : ''}" data-lb-tab="players">Players</button>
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
          : `<a href="#maps" class="btn btn-ghost btn-sm">Filter &amp; search all maps →</a>`
      }
    </div>

    <div class="table-card">
      <div class="table-scroll">
        ${tableHtml}
      </div>
    </div>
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

  document.querySelectorAll('[data-lb-sort]').forEach((th) => {
    th.addEventListener('click', () => {
      const key = th.dataset.lbSort;
      if (state.lbSort.key === key) {
        state.lbSort.dir = state.lbSort.dir === 'desc' ? 'asc' : 'desc';
      } else {
        state.lbSort = { key, dir: key === 'username' ? 'asc' : 'desc' };
      }
      renderLeaderboardsView();
    });
  });

  document.querySelectorAll('[data-open-profile]').forEach((tr) => {
    tr.addEventListener('click', () => {
      navigate(`#profile/${tr.dataset.openProfile}`);
    });
  });
}

// ============================================================================
// VIEW 3: MAPS (Skillset chips + live search + direct osu:// & .osz links)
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
  const skills = ['All', 'Stream', 'Chordstream', 'Jack', 'Tech', 'LN', 'Stamina'];

  main.innerHTML = `
    <div class="section-header">
      <div>
        <h1 class="section-title">${state.keys}K Chart Pool</h1>
        <p class="section-subtitle">Rated beatmap-rate combinations with direct osu!lazer deep links and .osz downloads.</p>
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

      <input type="search" id="maps-search-input" class="input search-input" placeholder="Search title, artist, mapper, diff…" value="${esc(state.mapsQuery)}" />
    </div>

    <div class="table-card">
      <div class="table-scroll">
        <table class="data-table">
          <thead>
            <tr>
              <th style="width:66px;">Rank</th>
              <th class="is-sortable" data-maps-sort="rating">Rating</th>
              <th>Beatmap</th>
              <th style="width:72px;">Rate</th>
              <th style="width:108px;">Skill</th>
              <th class="text-right is-sortable" data-maps-sort="stars">Stars</th>
              <th class="text-right is-sortable" data-maps-sort="bpm">BPM</th>
              <th class="text-right">OD</th>
              <th class="text-right is-sortable" data-maps-sort="ln_ratio">LN%</th>
              <th class="text-right">Links</th>
            </tr>
          </thead>
          <tbody id="maps-table-body" data-keys="${state.keys}">
            <tr><td colspan="10" class="text-center muted" style="padding:30px;">Loading charts…</td></tr>
          </tbody>
        </table>
      </div>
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
    tbody.innerHTML = `<tr><td colspan="10" class="text-center c-coral" style="padding:28px;">${esc(err.message)}</td></tr>`;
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
    tbody.innerHTML = `<tr><td colspan="10" class="text-center muted" style="padding:32px;">No ${state.keys}K beatmaps match your filter.</td></tr>`;
    return;
  }

  tbody.innerHTML = sorted
    .map(
      (m) => `
      <tr>
        <td>${renderRankBadge(m.letter_rank)}</td>
        <td class="mono">
          <strong>${Math.round(m.rating)}</strong>
          <span class="dim text-xs"> ±${Math.round(m.rd)}</span>
        </td>
        <td>
          <span class="map-cell-title">${esc(m.title)}</span>
          <span class="map-cell-sub">${esc(m.artist)} · [${esc(m.version)}] <span class="dim">by ${esc(m.creator)}</span></span>
        </td>
        <td class="mono">${fmtRate(m.rate)}</td>
        <td><span class="tag">${esc(m.dominant_skill)}</span></td>
        <td class="mono text-right">${Number(m.stars).toFixed(2)}★</td>
        <td class="mono text-right">${Math.round(m.bpm)}</td>
        <td class="mono text-right">${Number(m.od).toFixed(1)}</td>
        <td class="mono text-right">${Math.round(Number(m.ln_ratio || 0) * 100)}%</td>
        <td class="text-right">
          <div class="row-links">
            <a href="osu://b/${m.beatmap_id}" class="link-pill" title="Open directly in osu!lazer">lazer</a>
            <a href="https://osu.direct/d/${m.beatmapset_id}" target="_blank" rel="noopener noreferrer" class="link-pill" title="Download .osz">.osz</a>
            <a href="https://osu.ppy.sh/b/${m.beatmap_id}" target="_blank" rel="noopener noreferrer" class="link-pill" title="View on osu.ppy.sh">web</a>
          </div>
        </td>
      </tr>
    `
    )
    .join('');
}

// ============================================================================
// VIEW 4: PROFILE (Summary, Rating History SVG, 6-axis Skills, Matches + UR)
// ============================================================================
async function loadProfileView() {
  const main = document.getElementById('app-main');
  if (!main) return;

  const targetId = state.profileUserId || (state.user && state.user.user_id);
  if (!targetId) {
    main.innerHTML = `
      <div class="card empty-state">
        <h2 style="margin:0;">Sign in to view your Profile</h2>
        <p class="muted" style="margin:0;">Log in via osu! or Demo Mode, or pick any player from the Leaderboards.</p>
        <div style="display:flex; gap:10px; margin-top:8px;">
          <a href="#play" class="btn btn-primary">Go to Play</a>
          <a href="#leaderboards" class="btn btn-secondary">Browse Leaderboards</a>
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
    main.innerHTML = `<div class="card empty-state c-coral">${esc(err.message)}</div>`;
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
  const weakest = findWeakestSkill(ladder && ladder.skills);

  const matchList = Array.isArray(matches) ? matches : [];
  const matchRowsHtml =
    matchList.length === 0
      ? `<tr><td colspan="7" class="text-center muted" style="padding:30px;">No matches played yet.</td></tr>`
      : matchList
          .map(({ match: m, map }) => {
            const title = map ? map.title : `Beatmap #${m.beatmap_id}`;
            const sub = map ? `${map.artist} [${map.version}]` : '';
            const delta =
              m.mode === 'RANKED' && m.rating_after !== null && m.rating_after !== undefined
                ? m.rating_after - m.rating_before
                : null;
            const deltaCls = delta > 0 ? 'c-emerald' : delta < 0 ? 'c-coral' : 'dim';
            const resCls = m.result === 'WIN' ? 'tag-win' : m.result === 'ONGOING' ? 'tag-neutral' : 'tag-loss';
            const canInspect = m.has_analysis || m.score_id !== null;
            return `
              <tr>
                <td>
                  <span class="tag ${resCls}">${esc(m.result)}</span>
                  <span class="mono text-xs dim" style="margin-left:4px;">${m.mode === 'PRACTICE' ? 'PRAC' : 'RNK'}</span>
                </td>
                <td>${keyTag(m.keys)}</td>
                <td>
                  <span class="map-cell-title">${esc(title)}</span>
                  <span class="map-cell-sub">${esc(sub)}</span>
                </td>
                <td class="mono">${fmtRate(m.played_rate || m.rate)}</td>
                <td class="mono text-right">${m.accuracy !== null && m.accuracy !== undefined ? `${Number(m.accuracy).toFixed(2)}%` : '—'}</td>
                <td class="mono text-right ${deltaCls}">${delta !== null ? fmtDelta(delta) : '—'}</td>
                <td class="text-right">
                  <div style="display:inline-flex; align-items:center; gap:8px;">
                    <span class="mono text-xs dim">${fmtDateRelative(m.completed_at || m.created_at)}</span>
                    ${
                      canInspect
                        ? `<button type="button" class="btn btn-secondary btn-sm" data-inspect-match="${m.match_id}" data-inspect-title="${esc(title)} (${fmtRate(m.played_rate || m.rate)})">Inspect UR</button>`
                        : `<span class="mono text-xs dim">—</span>`
                    }
                  </div>
                </td>
              </tr>
            `;
          })
          .join('');

  main.innerHTML = `
    <section class="card profile-header">
      <div class="status-identity">
        ${renderAvatar(user, 'md')}
        <div>
          <div style="display:flex; align-items:center; gap:10px; flex-wrap:wrap;">
            <h1 class="section-title" style="margin:0;">${esc(user.username)}</h1>
            ${user.country_code ? `<span class="tag">${esc(user.country_code)}</span>` : ''}
            ${keyTag(state.keys)}
            ${renderRankBadge(rank, true)}
          </div>
          <div class="mono text-xs muted" style="margin-top:5px;">
            ${ladder && ladder.global_rank ? `Global #${ladder.global_rank} in ${state.keys}K` : `Unranked provisional in ${state.keys}K`}
            · osu! ID ${user.user_id}
          </div>
        </div>
      </div>

      <div class="status-metrics">
        <div class="metric-item">
          <span class="metric-label">Rating</span>
          <span class="metric-val">${rating} <span class="muted text-xs">±${rd}</span></span>
        </div>
        <div class="metric-item">
          <span class="metric-label">Record</span>
          <span class="metric-val"><span class="c-emerald">${wins}W</span> / <span class="c-coral">${losses}L</span></span>
        </div>
        <div class="metric-item">
          <span class="metric-label">Win Rate</span>
          <span class="metric-val">${fmtWinRate(wins, played)}</span>
        </div>
      </div>
    </section>

    <section class="profile-charts-grid">
      <div class="card">
        <div class="panel-heading">
          <span>Rating History (${state.keys}K)</span>
          <span class="mono text-xs muted">${(history || []).length} checkpoints</span>
        </div>
        ${renderRatingHistoryChart(history, { keys: state.keys })}
      </div>

      <div class="card" style="display:flex; flex-direction:column; justify-content:space-between; gap:16px;">
        <div>
          <div class="panel-heading">
            <span>6-Axis Skillset Offsets</span>
            <span class="mono text-xs muted">vs ${rating} base</span>
          </div>
          ${renderSkillOffsets(ladder && ladder.skills, rating)}
        </div>
        <div style="display:flex; align-items:center; justify-content:space-between; gap:10px; padding-top:12px; border-top:1px solid var(--border);">
          <span class="text-xs muted">Weakest axis: <strong class="c-coral">${esc(weakest.label)}</strong></span>
          <button type="button" class="btn btn-accent btn-sm" id="btn-practice-weakest">
            Practice Weakest (${esc(weakest.label)})
          </button>
        </div>
      </div>
    </section>

    <section class="table-card">
      <div style="padding: 16px 20px; border-bottom: 1px solid var(--border); display:flex; align-items:center; justify-content:space-between;">
        <h2 style="margin:0; font-size:1rem; font-weight:700;">Recent Matches</h2>
        <span class="mono text-xs muted">Last ${matchList.length} plays (4K &amp; 7K)</span>
      </div>
      <div class="table-scroll">
        <table class="data-table">
          <thead>
            <tr>
              <th style="width:126px;">Outcome</th>
              <th style="width:62px;">Keys</th>
              <th>Beatmap</th>
              <th style="width:74px;">Rate</th>
              <th class="text-right" style="width:92px;">Acc</th>
              <th class="text-right" style="width:88px;">Delta</th>
              <th class="text-right" style="width:176px;">Replay UR</th>
            </tr>
          </thead>
          <tbody>${matchRowsHtml}</tbody>
        </table>
      </div>
    </section>
  `;

  document.getElementById('btn-practice-weakest').addEventListener('click', async () => {
    state.practice.skill = weakest.label;
    if (!state.loggedIn) {
      showToast('Sign in first to start a Practice match.', 'info');
      navigate('#play');
      return;
    }
    if (state.ongoing) {
      showToast('Finish or resign your active match first.', 'info');
      navigate('#play');
      return;
    }
    navigate('#play');
    await handleQueuePractice({
      keys: state.keys,
      skill: weakest.label,
      target_acc: state.practice.target_acc,
      rating_offset: state.practice.rating_offset,
    });
  });

  document.querySelectorAll('[data-inspect-match]').forEach((btn) => {
    btn.addEventListener('click', () => {
      openUrDrawer(Number(btn.dataset.inspectMatch), btn.dataset.inspectTitle || '');
    });
  });
}

// ============================================================================
// VIEW 5: GUIDE (osu!lazer rules, mods, Glicko-2+, Tetr.io ranks, Replay UR)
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
    ['Z', '<10 plays'],
  ];

  const allowedMods = ['DT', 'NC', 'HT', 'DC', 'MR', 'CS', 'HR', 'SD', 'PF', 'HD', 'FI', 'FL', 'CO', 'MU'];
  const bannedMods = ['CL (Classic/Stable)', 'NF', 'EZ', 'HO (Hold Off)', 'NR (No Release)', 'DA (Diff Adjust)', 'RD (Random)'];

  main.innerHTML = `
    <div class="section-header">
      <div>
        <h1 class="section-title">osuPvM Guide &amp; Rules</h1>
        <p class="section-subtitle">Clientless osu!lazer Player vs. Map specifications, rating math, and replay diagnostics.</p>
      </div>
    </div>

    <div class="guide-grid">
      <article class="card guide-card">
        <h3>1. Strictly osu!lazer &amp; Clientless Flow</h3>
        <p>
          osuPvM requires no desktop companion app. Sign in with osu! OAuth2, draw a beatmap + rate pair, open the chart in <strong>osu!lazer</strong> via <code>osu://b/</code>, and complete the play within the <strong>10:00 timer</strong>.
        </p>
        <p>
          When you click <em>Check Lazer Score</em> (or enable 12s auto-detect), the server queries osu! API v2 directly, verifies timestamps, confirms the play is a native lazer score (no <code>CL</code> mod), and checks that your played rate is greater than or equal to the required rate.
        </p>
      </article>

      <article class="card guide-card">
        <h3>2. Mod Whitelist &amp; Disallowed Mods</h3>
        <p>
          Custom playback rates use osu!lazer's <code>speed_change</code> setting on DT/NC/HT/DC. Playing faster than the required rate is allowed; playing slower is rejected.
        </p>
        <div class="eyebrow c-emerald" style="margin-top:10px;">Whitelisted Mods</div>
        <div class="mod-list">
          ${allowedMods.map((m) => `<span class="tag tag-win">${m}</span>`).join('')}
        </div>
        <div class="eyebrow c-coral">Rejected Mods</div>
        <div class="mod-list" style="margin-bottom:0;">
          ${bannedMods.map((m) => `<span class="tag tag-loss">${m}</span>`).join('')}
        </div>
      </article>

      <article class="card guide-card">
        <h3>3. Continuous Glicko-2+ &amp; Skillset Vectors</h3>
        <p>
          Standard binary win/loss rating wastes accuracy information. osuPvM maps your accuracy margin around the <strong>95.0%</strong> threshold onto a smooth continuous score in <code>[0.0, 1.0]</code>: a 98.8% clear scores higher than a 95.1% scrape, and a 94.6% near-miss loses less rating than a fail or resign.
        </p>
        <p>
          Both player and chart ratings update simultaneously, rate wins/losses propagate monotonically across neighboring rates of the same beatmap, and every match refines your <strong>6-axis skillset offsets</strong> (Stream, Chordstream, Jack, Tech, LN, Stamina) within <code>[-250, +250]</code>.
        </p>
      </article>

      <article class="card guide-card">
        <h3>4. Server-Side Replay UR Diagnosis</h3>
        <p>
          After every completed play with an available osu!lazer replay, the server downloads the <code>.osr</code> payload and matches every press and LN release against the parsed <code>.osu</code> chart at the played rate.
        </p>
        <p>
          Each diagnosis report computes true <strong>Unstable Rate (UR)</strong>, mean millisecond offset, MA ratio (MAX:300), a 25-bin <code>-100ms..+100ms</code> hit-error histogram, per-column and Left vs. Right hand splits, LN tail release stability, and your 3 weakest 10-second windows with plain-English coaching insights.
        </p>
      </article>
    </div>

    <article class="card">
      <div class="panel-heading">
        <span>Tetr.io-Inspired Rank Tiers</span>
        <span class="mono text-xs muted">4K &amp; 7K rated independently · Provisional Z below 10 matches (5 for maps)</span>
      </div>
      <div class="tiers-grid">
        ${tiers
          .map(
            ([label, min]) => `
          <div class="tier-cell">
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

  // Bind 4K / 7K toggle
  document.querySelectorAll('[data-keys-btn]').forEach((btn) => {
    btn.addEventListener('click', () => setKeys(Number(btn.dataset.keysBtn)));
  });

  // Drawer close handlers
  const drawerBackdrop = document.getElementById('ur-drawer-backdrop');
  const drawerClose = document.getElementById('ur-drawer-close');
  if (drawerClose) drawerClose.addEventListener('click', closeUrDrawer);
  if (drawerBackdrop) {
    drawerBackdrop.addEventListener('click', (e) => {
      if (e.target === drawerBackdrop) closeUrDrawer();
    });
  }
  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && state.drawerMatchId !== null) {
      closeUrDrawer();
    }
  });

  // Check OAuth error query param from /api/auth/callback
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
