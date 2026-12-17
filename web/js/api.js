/**
 * osuPvM REST API Client
 * All endpoints live on same origin under /api/...
 */

async function request(path, options = {}) {
  const init = {
    credentials: 'same-origin',
    headers: {
      Accept: 'application/json',
      ...(options.body !== undefined ? { 'Content-Type': 'application/json' } : {}),
      ...(options.headers || {}),
    },
    ...options,
  };

  if (init.body !== undefined && typeof init.body !== 'string') {
    init.body = JSON.stringify(init.body);
  }

  const res = await fetch(path, init);
  let data = null;
  const contentType = res.headers.get('content-type') || '';
  if (contentType.includes('application/json')) {
    try {
      data = await res.json();
    } catch {
      data = null;
    }
  }

  if (!res.ok) {
    const message =
      (data && (data.error || data.message)) ||
      `Request failed (${res.status} ${res.statusText})`;
    const err = new Error(message);
    err.status = res.status;
    err.data = data;
    throw err;
  }

  return data;
}

export function getStats() {
  return request('/api/stats');
}

export function getMe() {
  return request('/api/me');
}

export function demoLogin(username) {
  return request('/api/auth/demo', {
    method: 'POST',
    body: { username },
  });
}

export function logout() {
  return request('/api/auth/logout', {
    method: 'POST',
  });
}

export function getOngoingMatch() {
  return request('/api/match/ongoing');
}

export function queueRanked(keys) {
  return request('/api/match/queue', {
    method: 'POST',
    body: { keys: Number(keys) },
  });
}

export function queuePractice({ keys, skill, target_acc, rating_offset }) {
  return request('/api/match/practice', {
    method: 'POST',
    body: {
      keys: Number(keys),
      skill,
      target_acc: Number(target_acc),
      rating_offset: Number(rating_offset),
    },
  });
}

export function submitMatch(payload = {}) {
  return request('/api/match/submit', {
    method: 'POST',
    body: payload,
  });
}

export function resignMatch() {
  return request('/api/match/resign', {
    method: 'POST',
  });
}

export function getMatchAnalysis(matchId) {
  return request(`/api/matches/${encodeURIComponent(matchId)}/analysis`);
}

export function getUserProfile(userId, keys = 4) {
  const params = new URLSearchParams({ keys: String(keys) });
  return request(`/api/users/${encodeURIComponent(userId)}?${params.toString()}`);
}

export function getUserLeaderboard(keys = 4, all = true) {
  const params = new URLSearchParams({
    keys: String(keys),
    all: all ? 'true' : 'false',
  });
  return request(`/api/leaderboard/users?${params.toString()}`);
}

export function getMapLeaderboard(keys = 4, skill = 'All', q = '') {
  const params = new URLSearchParams({
    keys: String(keys),
    skill: skill || 'All',
    q: q || '',
  });
  return request(`/api/leaderboard/maps?${params.toString()}`);
}
