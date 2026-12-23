/**
 * tonearm — Apple MusicKit runtime for the https://music.apple.com page.
 *
 * Injected via CDP Runtime.evaluate (embedded in the Rust binary with
 * include_str!). Self-contained ES2022, zero dependencies.
 *
 * Idempotent: re-evaluating reuses the existing window.__tonearm (and its
 * TTL caches) instead of clobbering them.
 *
 * Public surface (window.__tonearm):
 *   state() browse(category) play(params) control(action, params)
 *   queue(limit) queueAdd(params) rate(value, skipOnDislike)
 *   libraryAdd(catalogId) playlistAdd(nameOrId, catalogId) search(q, types, limit)
 */
(() => {
  'use strict';

  // ---------------------------------------------------------------------------
  // Idempotent bootstrap
  // ---------------------------------------------------------------------------
  const W = window;
  const PREV = W.__tonearm || null;
  // Build-time runtime hash: the Rust binary prepends `window.__tonearm_hash`
  // next to this script. Re-evaluate cleanly when it is unset (manual eval).
  if (PREV && PREV.__loaded === true && W.__tonearm_hash && PREV.__hash === W.__tonearm_hash) return PREV; // already loaded — keep caches
  const API = 'https://api.music.apple.com';

  // Reuse the previous cache store when re-injected, else a fresh Map.
  const _cache = (PREV && PREV._cache instanceof Map) ? PREV._cache : new Map();

  // ---------------------------------------------------------------------------
  // Utilities
  // ---------------------------------------------------------------------------
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);

  function err(e) {
    const msg = (e && (e.message || String(e))) || 'unknown_error';
    return { ok: false, error: msg };
  }

  function slugify(s) {
    return String(s || '')
      .toLowerCase()
      .normalize('NFD')
      .replace(/[\u0300-\u036f]/g, '')
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '');
  }

  /** Fisher–Yates in-place shuffle. */
  function fisherYates(arr) {
    for (let i = arr.length - 1; i > 0; i--) {
      const j = Math.floor(Math.random() * (i + 1));
      [arr[i], arr[j]] = [arr[j], arr[i]];
    }
    return arr;
  }

  function dedupe(arr) {
    const seen = new Set();
    const out = [];
    for (const x of arr) {
      const k = typeof x === 'string' ? x : JSON.stringify(x);
      if (!seen.has(k)) { seen.add(k); out.push(x); }
    }
    return out;
  }

  /** Build a query string from an object, skipping null/undefined/empty. */
  function qstr(obj) {
    const parts = [];
    for (const [k, v] of Object.entries(obj || {})) {
      if (v === undefined || v === null || v === '') continue;
      parts.push(encodeURIComponent(k) + '=' + encodeURIComponent(String(v)));
    }
    return parts.length ? '?' + parts.join('&') : '';
  }

  /** Safe single path segment: Apple ids are alphanumeric with ._- dots. */
  function safePathSeg(seg) {
    return /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(String(seg || ''));
  }

  // ---------------------------------------------------------------------------
  // TTL cache
  // ---------------------------------------------------------------------------
  function cget(key) {
    const e = _cache.get(key);
    if (!e) return undefined;
    if (e.exp && Date.now() > e.exp) { _cache.delete(key); return undefined; }
    return e.val;
  }
  function cset(key, val, ttlMs) {
    _cache.set(key, { val, exp: ttlMs ? Date.now() + ttlMs : 0 });
    return val;
  }

  const TTL = {
    reco: 15 * 60 * 1000,       // /v1/me/recommendations (mixes, stations, replay)
    radio: 60 * 60 * 1000,      // featured live-radio stations
    charts: 60 * 60 * 1000,     // charts
    genres: 6 * 60 * 60 * 1000, // genres
    libPls: 10 * 60 * 1000,     // /v1/me/library/playlists
    libTracks: 10 * 60 * 1000,  // library playlist track ids
  };

  // ---------------------------------------------------------------------------
  // Storefront language helpers
  // ---------------------------------------------------------------------------

  /** Fill the 'storefront:v1' cache via sessionInfo(false) once, then reuse it. */
  async function ensureStorefrontInfo() {
    let info = cget('storefront:v1');
    if (!info) {
      try { await sessionInfo(false); } catch (_) { /* keep defaults */ }
      info = cget('storefront:v1');
    }
    return info || { accountStorefront: null, defaultLanguageTag: null, supportedLanguageTags: [] };
  }

  /** Language tag for API `l=` params. preferEnglish=true picks an exact
   *  'en'/'en-*' supported tag (e.g. 'en-GB' on tr); false returns the
   *  default storefront tag. Null when unknown (qstr then omits l). */
  function storefrontLang(preferEnglish) {
    const info = cget('storefront:v1');
    const tags = (info && Array.isArray(info.supportedLanguageTags)) ? info.supportedLanguageTags : [];
    const def = (info && info.defaultLanguageTag) || null;
    if (preferEnglish) {
      const en = tags.find((t) => /^en(?:$|-)/i.test(String(t || '')));
      if (en) return en;
      if (def && /^en(?:$|-)/i.test(String(def))) return def;
      // M6: no English tag anywhere — en-US keeps metadata English instead
      // of leaking into an arbitrary storefront language.
      return 'en-US';
    }
    return def;
  }

  /** Local language tag: the default tag when it is non-English; else a
   *  supported tag whose 2-letter primary subtag matches the storefront id;
   *  else null. Prevents picking an unrelated secondary language (e.g.
   *  Arabic/Spanish) on an English-default storefront. */
  function localLangTag() {
    const info = cget('storefront:v1');
    const def = (info && info.defaultLanguageTag) || null;
    if (def && !/^en\b/i.test(String(def))) return def;
    const tags = (info && Array.isArray(info.supportedLanguageTags)) ? info.supportedLanguageTags : [];
    const sf = storefrontId();
    const cc = tags.find((t) => String(t || '').slice(0, 2).toLowerCase() === sf);
    return cc || null;
  }

  // ---------------------------------------------------------------------------
  // MusicKit / Apple API access
  // ---------------------------------------------------------------------------
  function getMusic() {
    try {
      if (W.MusicKit && typeof W.MusicKit.getInstance === 'function') {
        return W.MusicKit.getInstance();
      }
    } catch (_) { /* not ready yet */ }
    return null;
  }

  /** The player object ("mk") used throughout this module (MusicKit JS v3 flattens methods on instance). */
  function getMk() {
    const m = getMusic();
    if (!m) return null;
    if (typeof m.setQueue === 'function' || typeof m.play === 'function') return m;
    return m.player || m;
  }

  function devToken() {
    const m = getMusic();
    const tok = m && (m.developerToken || m.devToken);
    return tok ? String(tok) : null;
  }

  function userToken() {
    const m = getMusic();
    const tok = m && m.musicUserToken;
    return tok ? String(tok) : null;
  }

  function storefrontId() {
    const m = getMusic();
    const raw = (m && (m.storefrontCountryCode || m.storefrontId))
      ? String(m.storefrontCountryCode || m.storefrontId)
      : null;
    // Only two-letter codes may leak into /v1/catalog/<id>/ — a numeric
    // storefrontId must never end up in a URL path.
    let sf = (raw && /^[a-z]{2}$/i.test(raw)) ? raw : null;
    if (!sf) {
      // music.apple.com/<cc>/... — the storefront lives in the URL path, not the hostname.
      const match = String((W.location && W.location.href) || '').match(/^https?:\/\/music\.apple\.com\/([a-z]{2})(?:\/|\?|#|$)/i);
      if (match) sf = match[1];
    }
    if (!sf) {
      const cached = cget('storefront:v1');
      if (cached && cached.accountStorefront) sf = String(cached.accountStorefront);
    }
    return (sf || 'us').toLowerCase();
  }

  function authInfo() {
    const m = getMusic();
    return {
      musickit: !!m,
      devToken: !!devToken(),
      userToken: !!userToken(),
      storefront: storefrontId(),
    };
  }

  function headers(extra) {
    const h = Object.assign({ Accept: 'application/json' }, extra || {});
    const dt = devToken();
    const ut = userToken();
    if (dt) h.Authorization = 'Bearer ' + dt;
    if (ut) h['Music-User-Token'] = ut;
    return h;
  }

  /**
   * Fetch against api.music.apple.com with auth headers.
   * Returns parsed JSON (or null for empty bodies); throws on !res.ok.
   */
  async function apiFetch(path, opts = {}) {
    const init = { method: opts.method || 'GET', headers: headers(opts.headers) };
    if (opts.body !== undefined) {
      init.headers['Content-Type'] = 'application/json';
      init.body = typeof opts.body === 'string' ? opts.body : JSON.stringify(opts.body);
    }
    const res = await fetch(API + path, init);
    const text = await res.text();
    let json = null;
    if (text) { try { json = JSON.parse(text); } catch (_) { /* keep null */ } }
    if (!res.ok) {
      const e = new Error(
        (json && json.errors && json.errors[0] &&
          (json.errors[0].detail || json.errors[0].title)) ||
        ('HTTP ' + res.status)
      );
      e.status = res.status;
      e.json = json;
      throw e;
    }
    return json;
  }

  // ---------------------------------------------------------------------------
  // Item normalization
  // ---------------------------------------------------------------------------
  const SING_TO_PLURAL = {
    song: 'songs', songs: 'songs',
    album: 'albums', albums: 'albums',
    playlist: 'playlists', playlists: 'playlists',
    artist: 'artists', artists: 'artists',
    station: 'stations', stations: 'stations',
  };

  /** Plural -> singular, for canonical `catalog:<resource>:<id>` refs. */
  const PLURAL_TO_SING = {
    songs: 'song', albums: 'album', playlists: 'playlist',
    stations: 'station', artists: 'artist',
  };

  function plural(type) {
    return SING_TO_PLURAL[String(type || '').toLowerCase()] || String(type || '');
  }

  function itemTitle(it) {
    if (!it) return null;
    const a = it.attributes || {};
    return a.name || a.alternateName || null;
  }

  function itemArtist(it) {
    if (!it) return null;
    const a = it.attributes || {};
    if (a.artistName) return a.artistName;
    const rel = it.relationships && it.relationships.artists && it.relationships.artists.data;
    if (Array.isArray(rel) && rel.length) {
      return rel.map((x) => (x.attributes && x.attributes.name) || '').filter(Boolean).join(', ');
    }
    return null;
  }

  /**
   * Canonical numeric catalog id for a now-playing/library item.
   * Checks attributes.playParams.id, then the bare id, stripping the "i." prefix.
   */
  function catalogIdOf(it) {
    if (!it) return null;
    const a = it.attributes || {};
    const pp = a.playParams || it.playParams || {};
    for (const cand of [pp.catalogId, it.catalogId, pp.id, it.id]) {
      if (cand === undefined || cand === null) continue;
      const s = String(cand);
      if (s) return s;
    }
    return null;
  }

  /**
   * Canonical catalog id for a library-track resource. Prefers
   * playParams.catalogId / reportingId, then accepts only digit-bearing
   * prefixed ids ("i.<digits>" / "a.<digits>") or bare numeric ids; anything
   * else (e.g. full library ids like 'i.mmpNXVbuKXeVKq') is rejected so the
   * caller falls back to the full library id.
   */
  function trackCatalogId(r) {
    if (!r) return null;
    const pp = (r.attributes && r.attributes.playParams) || r.playParams || {};
    for (const cand of [pp.catalogId, pp.reportingId, pp.id, r.id]) {
      if (cand === undefined || cand === null) continue;
      const s = String(cand);
      const m = s.match(/^[ai]\.([0-9]+)$/i);
      if (m) return m[1];
      if (/^[0-9]+$/.test(s)) return s;
    }
    return null;
  }

  function isLiveItem(it) {
    if (!it) return false;
    const a = it.attributes || {};
    if (a.isLive === true) return true;
    const t = String(it.type || '');
    if ((t === 'stations' || t === 'live-stations') && (a.url || a.streamUrl)) return true;
    return false;
  }

  // ---------------------------------------------------------------------------
  // Playback state helpers
  // ---------------------------------------------------------------------------
  function liveState() {
    const mk = getMk();
    if (!mk) return false;
    if (typeof mk.isLive === 'boolean') return mk.isLive;
    return isLiveItem(mk.nowPlayingItem);
  }

  function playbackStateOf(mk) {
    if (!mk) return 'idle';
    if (mk.isPlaying) return 'playing';
    if (mk.nowPlayingItem) return 'paused';
    return 'idle';
  }

  function queueLengthOf(mk) {
    if (!mk) return null;
    if (mk.queue && isNum(mk.queue.length)) return mk.queue.length;
    if (isNum(mk.queueLength)) return mk.queueLength;
    if (Array.isArray(mk.queue && mk.queue.items)) return mk.queue.items.length;
    if (Array.isArray(mk.queue)) return mk.queue.length;
    return null;
  }

  function queueItemsOf(mk) {
    if (Array.isArray(mk.queue && mk.queue.items)) return mk.queue.items;
    if (Array.isArray(mk.queue)) return mk.queue;
    if (Array.isArray(mk.playQueue)) return mk.playQueue;
    return [];
  }

  function queuePositionOf(mk, items) {
    if (mk.queue && isNum(mk.queue.position)) return mk.queue.position;
    if (isNum(mk.nowPlayingItemIndex)) return mk.nowPlayingItemIndex;
    const cur = mk.nowPlayingItem;
    if (cur && Array.isArray(items)) {
      const idx = items.findIndex((x) => x && (x === cur || x.id === cur.id));
      if (idx >= 0) return idx;
    }
    return -1;
  }

  /** Wait until mk.isPlaying && (live || currentPlaybackTime > 0), up to
   *  timeoutMs. While the player sits in a transitional state (Apple
   *  MusicKit PlaybackStates: loading=1, waiting=8, stalled=9) the deadline
   *  stretches up to a hard cap of 12000ms, so slow starts are not misread
   *  as playback_failed. */
  async function waitPlaying(mk, timeoutMs = 4500) {
    const HARD_CAP_MS = 12000;
    const t0 = Date.now();
    while (true) {
      const elapsed = Date.now() - t0;
      let deadline = timeoutMs;
      try {
        if (mk.isPlaying && (liveState() || (mk.currentPlaybackTime || 0) > 0)) return true;
        const st = mk.playbackState;
        if (st === 1 || st === 8 || st === 9) deadline = HARD_CAP_MS;
      } catch (_) { /* keep polling */ }
      if (elapsed >= deadline) return false;
      await sleep(150);
    }
  }

  /** Wait for nowPlayingItem.id to change from beforeId, up to timeoutMs. */
  async function waitItemIdChange(mk, beforeId, timeoutMs = 4000) {
    const t0 = Date.now();
    while (Date.now() - t0 < timeoutMs) {
      await sleep(150);
      try {
        const cur = (mk.nowPlayingItem && mk.nowPlayingItem.id) || null;
        if (cur && cur !== beforeId) return true;
      } catch (_) { /* keep polling */ }
    }
    return false;
  }

  /**
   * Returns a preview_only failure (after best-effort stop) when playback is a
   * 30-second preview, else null. Called right after playback starts.
   */
  function previewOnlyResult(mk) {
    try {
      const trackDurationSec = isNum(mk.currentPlaybackDuration) ? mk.currentPlaybackDuration : 0;
      const item = mk.nowPlayingItem || null;
      const a = (item && item.attributes) || {};
      const catalogDurationMs = isNum(a.durationInMillis) ? a.durationInMillis : 0;
      const shortTrack = trackDurationSec > 0 && trackDurationSec <= 31 && catalogDurationMs > 60000;
      if (mk.previewOnly !== true && !shortTrack) return null;
      try {
        if (typeof mk.stop === 'function') Promise.resolve(mk.stop()).catch(() => {});
        else if (typeof mk.pause === 'function') mk.pause();
      } catch (_) { /* ignore */ }
      return {
        ok: false,
        error: 'preview_only',
        detail: {
          sessionPreviewOnly: mk.previewOnly === true,
          storefront: mk.storefrontCountryCode || null,
          pageUrl: W.location.href,
          duration: trackDurationSec,
          catalogDurationMs,
        },
      };
    } catch (_) {
      return null;
    }
  }

  function playResult(mk, label) {
    const item = (mk && mk.nowPlayingItem) || null;
    const a = (item && item.attributes) || {};
    const isLive = liveState();
    return {
      ok: true,
      label: label || null,
      title: itemTitle(item),
      artist: itemArtist(item),
      isLive,
      now: {
        title: itemTitle(item),
        artist: itemArtist(item),
        itemId: (item && item.id) || null,
        catalogId: catalogIdOf(item),
        isLive,
        pos: isNum(mk.currentPlaybackTime) ? mk.currentPlaybackTime : 0,
        duration: isNum(a.duration) ? a.duration : null,
      },
      auth: authInfo(),
      storefront: storefrontId(),
    };
  }

  // ---------------------------------------------------------------------------
  // 1. state()
  // ---------------------------------------------------------------------------
  async function state() {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };

      const item = mk.nowPlayingItem || null;
      const a = (item && item.attributes) || {};

      return {
        ok: true,
        isPlaying: !!mk.isPlaying,
        playbackState: playbackStateOf(mk),
        isLive: liveState(),
        item: item ? { id: item.id || null, type: item.type || null, name: itemTitle(item) } : null,
        title: itemTitle(item),
        artist: itemArtist(item),
        album: a.albumName || null,
        itemId: (item && item.id) || null,
        catalogId: catalogIdOf(item),
        pos: isNum(mk.currentPlaybackTime) ? mk.currentPlaybackTime : 0,
        queueLen: queueLengthOf(mk),
        currentTime: isNum(mk.currentPlaybackTime) ? mk.currentPlaybackTime : 0,
        duration: isNum(a.duration) ? a.duration : null,
        shuffleMode: mk.shuffleMode !== undefined ? mk.shuffleMode : null,
        repeatMode: mk.repeatMode !== undefined ? mk.repeatMode : null,
        autoplayEnabled: ('autoplayEnabled' in mk) ? !!mk.autoplayEnabled : null,
        auth: authInfo(),
        storefront: storefrontId(),
      };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 2. browse(category)
  // ---------------------------------------------------------------------------

  /** /v1/me/recommendations flattened across groups with a 15-minute cache. */
  async function recommendations() {
    const key = 'recs_v2';
    const hit = cget(key);
    if (hit) return hit;
    const j = await apiFetch('/v1/me/recommendations' + qstr({ l: storefrontLang(true), limit: 30 }));
    const groups = Array.isArray(j && j.data) ? j.data : [];
    const flat = [];
    for (const g of groups) {
      const contents = g && g.relationships && g.relationships.contents && g.relationships.contents.data;
      if (Array.isArray(contents)) {
        for (const it of contents) flat.push(it);
      } else if (g) {
        flat.push(g);
      }
    }
    return cset(key, flat, TTL.reco);
  }

  /** /v1/me/library/playlists with a 10-minute cache. */
  async function libraryPlaylists() {
    const key = 'libpls_v1';
    const hit = cget(key);
    if (hit) return hit;
    const j = await apiFetch('/v1/me/library/playlists' + qstr({ l: storefrontLang(true), limit: 100 }));
    const data = Array.isArray(j && j.data) ? j.data : [];
    return cset(key, data, TTL.libPls);
  }

  function mixSlug(name) {
    const n = String(name || '').toLowerCase().replace(/!+$/g, '').trim();
    if (n === 'your essentials' || n === 'essentials' || n === 'favorites' || n === 'favorites mix' || n === 'favourite songs') return 'essentials';
    if (n === 'new music' || n === 'new music mix' || n === 'new-music') return 'new-music';
    if (n === 'heavy rotation' || n === 'heavy rotation mix' || n === 'heavy-rotation') return 'heavy-rotation';
    if (n === 'get up' || n === 'get up mix' || n === 'get-up') return 'get-up';
    if (n === 'chill' || n === 'chill mix') return 'chill';
    if (n === 'friends' || n === 'friends mix') return 'friends';
    return null;
  }

  async function browseMixes() {
    const data = await recommendations();
    const out = [];
    const seen = new Set();
    for (const it of data) {
      if (!it || it.type !== 'playlists') continue;
      const id = String(it.id || '');
      const pt = it.attributes && it.attributes.playlistType;
      if (!(pt === 'personal-mix' || id.startsWith('pl.pm-'))) continue;
      const slug = mixSlug(it.attributes && it.attributes.name);
      if (slug && !seen.has(slug)) {
        seen.add(slug);
        out.push({ ref: 'mix:' + slug, id, name: (it.attributes && it.attributes.name) || null });
      }
    }
    return { ok: true, category: 'mixes', items: out };
  }

  async function browseStations() {
    const data = await recommendations();
    const out = [];
    for (const it of data) {
      if (!it || it.type !== 'stations') continue;
      const id = String(it.id || '');
      const name = (it.attributes && it.attributes.name) || (it.attributes && it.attributes.stationName) || null;
      let ref;
      let kind;
      if (id.startsWith('ra.u-')) { ref = 'station:personal'; kind = 'personal'; }
      else if (id.startsWith('ra.q-')) { ref = 'station:discovery'; kind = 'discovery'; }
      else { ref = 'station:artist:' + id; kind = 'artist'; }
      out.push({ ref, id, name, kind });
    }
    return { ok: true, category: 'stations', items: out };
  }

  function radioSlug(name) {
    const n = String(name || '').toLowerCase().trim();
    if (n.startsWith('apple music ')) {
      const tail = n.slice('apple music '.length);
      if (tail === '1') return 'apple-music-1';
      if (tail === 'hits') return 'hits';
      if (tail === 'country') return 'country';
      if (tail === 'club') return 'club';
      if (tail === 'chill') return 'chill';
    }
    if (n === 'musica uno' || n === 'música uno' || n === 'apple música uno' || n === 'apple musica uno') return 'musica-uno';
    return slugify(n);
  }

  async function browseRadio() {
    const key = 'radio_v1';
    const hit = cget(key);
    if (hit) return { ok: true, category: 'radio', items: hit };
    const j = await apiFetch('/v1/catalog/' + storefrontId() + '/stations' +
      qstr({ 'filter[featured]': 'apple-music-live-radio', l: storefrontLang(true) }));
    const data = Array.isArray(j && j.data) ? j.data : [];
    const items = [];
    for (const it of data) {
      const slug = radioSlug(it.attributes && it.attributes.name);
      const id = String(it.id || '');
      if (slug && id) {
        items.push({ ref: 'radio:' + slug, id, name: (it.attributes && it.attributes.name) || null });
      }
    }
    return { ok: true, category: 'radio', items: cset(key, items, TTL.radio) };
  }

  /**
   * Flatten a charts JSON payload into [{chart, id, type, name}].
   * Apple's real /charts shape is { results: { songs: [{chart, name, data}],
   * playlists: [...], dailyGlobalTopCharts: [...], cityCharts: [...] }, meta };
   * a bare { data: [...] } payload still works as a fallback.
   */
  function flattenChartJson(j) {
    const items = [];
    const results = (j && j.results) || null;
    if (results && typeof results === 'object') {
      for (const bucket of ['songs', 'playlists', 'dailyGlobalTopCharts', 'cityCharts']) {
        const entries = Array.isArray(results[bucket]) ? results[bucket] : [];
        for (const entry of entries) {
          const chartName = (entry && entry.chart) || (entry && entry.name) || bucket;
          const rows = Array.isArray(entry && entry.data) ? entry.data : [];
          for (const r of rows) {
            items.push({
              chart: chartName,
              id: String((r && r.id) || ''),
              type: (r && r.type) || (bucket === 'songs' ? 'songs' : 'playlists'),
              name: (r && r.attributes && r.attributes.name) || null,
            });
          }
        }
      }
      if (items.length) return items;
    }
    // Fallback: a direct { data: [...] } payload of chart resources.
    const data = Array.isArray(j && j.data) ? j.data : [];
    for (const chart of data) {
      const chartName = (chart && chart.attributes && chart.attributes.name) || (chart && chart.id) || null;
      const rel = (chart && chart.relationships) || {};
      let found = false;
      for (const t of ['songs', 'playlists']) {
        const arr = rel[t] && rel[t].data;
        if (Array.isArray(arr)) {
          found = true;
          for (const r of arr) {
            items.push({
              chart: chartName,
              id: String((r && r.id) || ''),
              type: (r && r.type) || t,
              name: (r && r.attributes && r.attributes.name) || null,
            });
          }
        }
      }
      if (!found && chart && chart.attributes) {
        items.push({
          chart: chartName,
          id: String(chart.id || ''),
          type: chart.type || null,
          name: chart.attributes.name || null,
        });
      }
    }
    return items;
  }

  async function browseReplay() {
    const recos = await recommendations();
    const libPls = await libraryPlaylists();

    const byId = new Map();
    const add = (it) => {
      if (!it || (it.type !== 'playlists' && it.type !== 'library-playlists')) return;
      const id = String(it.id || '');
      if (!id || byId.has(id)) return;
      const a = it.attributes || {};
      const gid = String((a.playParams && a.playParams.globalId) || '');
      const url = String(a.url || '');
      const isReplay =
        a.playlistType === 'replay' ||
        id.startsWith('pl.rp-') ||
        gid.startsWith('pl.rp-') ||
        /replay/i.test(url);
      if (!isReplay) return;
      const name = a.name || null;
      const ym = String(name || '').match(/\b(20\d{2})\b/);
      const year = ym ? ym[1] : null;
      byId.set(id, {
        ref: year ? 'replay:' + year : 'replay:all-time',
        id, name, year,
      });
    };

    for (const it of recos) add(it);
    for (const it of libPls) add(it);

    // Sort: newest years first, all-time last.
    const items = [...byId.values()].sort((x, y) => {
      if (x.year && y.year) return Number(y.year) - Number(x.year);
      if (x.year) return -1;
      if (y.year) return 1;
      return 0;
    });
    return { ok: true, category: 'replay', items };
  }

  async function browseCharts() {
    // M6: cache key includes the resolved language.
    const key = 'charts_v1:' + String(storefrontLang(true) || 'any');
    const hit = cget(key);
    if (hit) return { ok: true, category: 'charts', items: hit };
    const j = await apiFetch('/v1/catalog/' + storefrontId() + '/charts' +
      qstr({ types: 'songs,playlists', with: 'dailyGlobalTopCharts,cityCharts', l: storefrontLang(true), limit: 20 }));
    const items = flattenChartJson(j);
    cset(key, items, TTL.charts);
    return { ok: true, category: 'charts', items };
  }

  async function browseGenres() {
    // M6: cache key includes the resolved language.
    const key = 'genres_v1:' + String(storefrontLang(true) || 'any');
    const hit = cget(key);
    if (hit) return { ok: true, category: 'genres', items: hit };
    const j = await apiFetch('/v1/catalog/' + storefrontId() + '/genres' + qstr({ l: storefrontLang(true), limit: 50 }));
    const data = Array.isArray(j && j.data) ? j.data : [];
    const items = data.map((g) => ({ id: String(g.id || ''), name: (g.attributes && g.attributes.name) || null }));
    cset(key, items, TTL.genres);
    return { ok: true, category: 'genres', items };
  }

  // ---------------------------------------------------------------------------
  // P2: curator & radio-show directory (read-only discovery)
  //
  // Parametric browse categories (validated by Rust BrowseCategory before the
  // CDP eval):
  //   curator:<kind>:<id>    kind = apple-curators | curators -> the curator's
  //                         playlists via the documented
  //                         /v1/catalog/<sf>/<kind>/<id>/playlists endpoint.
  //                         Curators are directories, never playable.
  //   radio-show:<id>       the station id carrying the show; resolves the
  //                         show via /v1/catalog/<sf>/stations/<id>/radio-show
  //                         (an apple-curators resource, kind Show) and
  //                         verifies every returned id with a radio-show
  //                         lookup before emitting refs.
  //   episodes:<id>         show name -> /v1/search types=stations (bounded
  //                         candidates) -> radio-show id verification per
  //                         candidate station. Episodes are stations; refs are
  //                         catalog:station:<id> for normal playback. No
  //                         documented full-archive endpoint exists, so the
  //                         response is explicitly marked partial.
  // ---------------------------------------------------------------------------

  const CURATOR_KINDS = ['apple-curators', 'curators'];
  const CURATOR_LIMIT = 10;   // hard limit, no cursor pagination
  const EPISODE_CANDIDATES = 10; // bounded /v1/search stations candidates
  const EPISODE_VERIFY = 5;      // bounded radio-show verification requests

  function parseParametricCategory(raw) {
    const s = String(raw || '').trim();
    if (!s) return { ok: false, error: 'empty_category' };
    if (!s.includes(':')) return { ok: true, static: s.toLowerCase() };
    const parts = s.split(':');
    const head = String(parts[0] || '').toLowerCase();
    if (head === 'curator') {
      if (parts.length !== 3) return { ok: false, error: 'curator category must be curator:<kind>:<id>' };
      const kind = String(parts[1] || '').toLowerCase();
      const id = String(parts[2] || '').trim();
      if (!CURATOR_KINDS.includes(kind)) {
        return { ok: false, error: 'unknown curator kind: ' + kind + ' (expected apple-curators or curators)' };
      }
      if (!safePathSeg(id)) return { ok: false, error: 'invalid curator id segment' };
      return { ok: true, parametric: 'curator', kind, id };
    }
    if (head === 'radio-show' || head === 'episodes') {
      if (parts.length !== 2) {
        return { ok: false, error: head + ' category must be ' + head + ':<stationId>' };
      }
      const id = String(parts[1] || '').trim();
      if (!safePathSeg(id)) return { ok: false, error: 'invalid ' + head + ' station id segment' };
      return { ok: true, parametric: head, id };
    }
    return { ok: false, error: 'unknown_category: ' + s };
  }

  /** GET a documented relationship path; network/API errors are never masked
   *  (they propagate to browse()'s catch -> err(e)). */
  async function fetchRelationship(path, extraParams) {
    const j = await apiFetch(path + qstr({ l: storefrontLang(true), ...(extraParams || {}) }));
    const rows = Array.isArray(j && j.data) ? j.data : [];
    return { rows: rows.filter(Boolean), next: (j && j.next) || null };
  }

  /** fetchRelationship, but a 404 from the relationship means "empty". */
  async function fetchRelationshipOrEmpty(path, extraParams) {
    try {
      return await fetchRelationship(path, extraParams);
    } catch (e) {
      if (e && e.status === 404) return { rows: [], next: null };
      throw e;
    }
  }

  async function browseCuratorDirectory(kind, id) {
    const category = 'curator:' + kind + ':' + id;
    const { rows, next } = await fetchRelationship(
      '/v1/catalog/' + storefrontId() + '/' + kind + '/' + encodeURIComponent(id) + '/playlists',
      { limit: CURATOR_LIMIT });
    const items = rows.map((r) => {
      const a = r.attributes || {};
      // Playlists are the playable surface of a curator directory; the
      // curator itself is never playable.
      return { ref: 'catalog:playlist:' + String(r.id || ''), id: String(r.id || ''), name: a.name || null, type: 'playlist' };
    });
    return { ok: true, category, kind, id, items, limit: CURATOR_LIMIT, partial: Boolean(next) };
  }

  async function browseRadioShow(stationId) {
    const category = 'radio-show:' + stationId;
    const { rows } = await fetchRelationshipOrEmpty('/v1/catalog/' + storefrontId() + '/stations/' + encodeURIComponent(stationId) + '/radio-show');
    const shows = [];
    for (const r of rows) {
      const t = String(r.type || '').toLowerCase();
      const a = r.attributes || {};
      if (t === 'apple-curators' || String(a.curatorKind || a.kind || '').toLowerCase() === 'show') {
        shows.push({
          ref: null,
          browseRef: 'curator:apple-curators:' + String(r.id || ''),
          episodesRef: 'episodes:' + stationId,
          type: 'apple-curators',
          id: String(r.id || ''),
          name: a.name || null,
          kind: String(a.curatorKind || a.kind || 'Show'),
        });
      }
    }
    return { ok: true, category, station: stationId, shows, items: shows };
  }

  async function browseEpisodes(showStationId) {
    const category = 'episodes:' + showStationId;
    // 1) Resolve the show name from the documented radio-show relationship.
    const { rows: showRows } = await fetchRelationshipOrEmpty('/v1/catalog/' + storefrontId() + '/stations/' + encodeURIComponent(showStationId) + '/radio-show');
    const show = showRows.find((r) => {
      const t = String(r.type || '').toLowerCase();
      const a = r.attributes || {};
      return t === 'apple-curators' || String(a.curatorKind || a.kind || '').toLowerCase() === 'show';
    });
    if (!show) return { ok: true, category, station: showStationId, show: null, items: [], partial: true, note: 'no radio show on this station' };
    const showName = String((show.attributes && show.attributes.name) || '').trim();
    if (!showName) return { ok: true, category, station: showStationId, show: { id: String(show.id || ''), name: null }, items: [], partial: true, note: 'show name unavailable; episode search skipped' };

    // 2) Bounded candidate search: episodes are represented by stations.
    const sj = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
      qstr({ term: showName, types: 'stations', l: storefrontLang(true), limit: EPISODE_CANDIDATES }));
    const candRows = ((sj && sj.results && sj.results.stations && sj.results.stations.data) || []).filter(Boolean);

    // 3) Collect up to EPISODE_VERIFY unique candidates, then verify them in
    //    parallel: 404 drops the candidate, auth/rate-limit errors propagate,
    //    any other error is counted and drops the candidate.
    const candidates = [];
    const seen = new Set();
    let truncated = false;
    for (const r of candRows) {
      const cid = String(r.id || '');
      if (!cid || seen.has(cid)) continue;
      seen.add(cid);
      if (candidates.length >= EPISODE_VERIFY) { truncated = true; break; }
      candidates.push(r);
    }
    let verifyErrors = 0;
    const results = await Promise.all(candidates.map(async (r) => {
      const cid = String(r.id || '');
      try {
        const vr = await fetchRelationship('/v1/catalog/' + storefrontId() + '/stations/' + encodeURIComponent(cid) + '/radio-show');
        return vr.rows.some((x) => String(x.id || '') === String(show.id || ''));
      } catch (e) {
        if (e && e.status === 404) return null;
        if (e && (e.status === 401 || e.status === 403 || e.status === 429)) throw e;
        verifyErrors += 1;
        return null;
      }
    }));
    const items = [];
    candidates.forEach((r, i) => {
      if (!results[i]) return;
      const a = r.attributes || {};
      // Episodes play through the normal station path.
      items.push({ ref: 'catalog:station:' + String(r.id || ''), id: String(r.id || ''), name: a.name || showName, type: 'station', showId: String(show.id || '') });
    });
    return { ok: true, category, station: showStationId, show: { id: String(show.id || ''), name: showName }, items, partial: true, truncated, verifyErrors, note: 'search-verified episodes only; no documented full-archive endpoint' };
  }

  async function browseParametric(parsed) {
    if (parsed.parametric === 'curator') return await browseCuratorDirectory(parsed.kind, parsed.id);
    if (parsed.parametric === 'radio-show') return await browseRadioShow(parsed.id);
    return await browseEpisodes(parsed.id);
  }

  // ---------------------------------------------------------------------------
  // Genre directory (EN + local names by Apple Genre ID)
  // ---------------------------------------------------------------------------

  /** 'r-n-b' -> 'r&b', 'kids' -> 'children' and friends, after hyphen->space. */
  const GENRE_ALIASES = {
    'r n b': 'r&b',
    'rnb': 'r&b',
    'r-n-b': 'r&b',
    'kids': 'children',
  };

  function normGenre(s) {
    let n = String(s || '').toLowerCase().trim().replace(/-/g, ' ').replace(/\s+/g, ' ');
    if (GENRE_ALIASES[n]) n = GENRE_ALIASES[n];
    return n;
  }

  /** EN + local genre names merged per Apple Genre ID, cached under
   *  'genredir:<storefront>' for TTL.genres. Both fetches are best-effort. */
  async function genreDirectory() {
    const sf = storefrontId();
    // M6: resolve language first so the cache key is language-aware.
    await ensureStorefrontInfo();
    const enTag = storefrontLang(true);
    const key = 'genredir:' + sf + ':' + String(enTag || 'any');
    const hit = cget(key);
    if (hit) return hit;
    const locTag = localLangTag();
    const useLocal = !!(locTag && locTag !== enTag);
    // P1-5: remember whether the local genre fetch actually succeeded, so an
    // incomplete directory is never cached.
    let localOk = false;
    const enJ = await apiFetch('/v1/catalog/' + sf + '/genres' + qstr({ l: enTag, limit: 100 })).catch(() => null);
    const enRows = Array.isArray(enJ && enJ.data) ? enJ.data : [];
    const localById = new Map();
    if (useLocal) {
      try {
        const locJ = await apiFetch('/v1/catalog/' + sf + '/genres' + qstr({ l: locTag, limit: 100 }));
        const locRows = Array.isArray(locJ && locJ.data) ? locJ.data : [];
        for (const g of locRows) localById.set(String(g.id), g);
        localOk = true;
      } catch (_) { /* best-effort */ }
    }
    const items = enRows.map((g) => {
      const id = String(g.id || '');
      const loc = localById.get(id);
      return {
        id,
        enName: (g.attributes && g.attributes.name) || null,
        localName: loc ? ((loc.attributes && loc.attributes.name) || null) : null,
      };
    });
    // M4/P1-5: never cache an empty OR incomplete directory — a transient
    // EN or local fetch failure must not poison the cache for the whole
    // TTL (a directory missing localized names would silently degrade
    // genre matching for the entire TTL).
    if (items.length && (!useLocal || (localOk && items.every((g) => g.localName)))) cset(key, items, TTL.genres);
    return items;
  }

  /** Match a canonical slug ('rock', 'r-n-b', 'kids', 'bossa-nova', ...)
   *  against directory enName/localName: exact first, then word-boundary
   *  include. Returns { id, enName, localName } or null. */
  async function lookupGenre(slug) {
    const dir = await genreDirectory();
    const want = normGenre(slug);
    if (!want) return null;
    const exact = dir.find((g) => normGenre(g.enName) === want || normGenre(g.localName) === want);
    if (exact) return exact;
    // H5: normalize both sides and match on Unicode word boundaries so
    // 'r-n-b', 'Hip-Hop/Rap', 'Bossa Nova' and Cyrillic names all match.
    const variants = wordVariants(want);
    const boundary = dir.find((g) => {
      const hay = normText(g.enName) + ' ' + normText(g.localName);
      return variants.some((v) =>
        new RegExp('(?<![\\p{L}\\p{N}])' + escRe(v) + '(?![\\p{L}\\p{N}])', 'iu').test(hay));
    });
    return boundary || null;
  }

  // ---------------------------------------------------------------------------
  // Browse: history / playlists / moods
  // ---------------------------------------------------------------------------

  async function browseHistory() {
    let j = null;
    try {
      j = await apiFetch('/v1/me/recent/played' + qstr({ limit: 10 }));
    } catch (_) {
      j = await apiFetch('/v1/me/recent/played/tracks' + qstr({ limit: 10 }));
    }
    const rows = Array.isArray(j && j.data) ? j.data : [];
    const items = rows.filter(Boolean).map((r) => {
      const t = String(r.type || '').toLowerCase();
      const sing = PLURAL_TO_SING[t] || t;
      // M11: library-* rows get canonical library refs so resolveRef can
      // play them ('library-albums' -> 'library:album:<id>').
      const libKind = t.startsWith('library-')
        ? (PLURAL_TO_SING[t.slice('library-'.length)] || t.slice('library-'.length))
        : null;
      return {
        id: String(r.id || ''),
        type: sing,
        name: (r.attributes && r.attributes.name) || null,
        artist: itemArtist(r),
        ref: libKind ? 'library:' + libKind + ':' + String(r.id || '')
                     : 'catalog:' + sing + ':' + String(r.id || ''),
      };
    });
    return { ok: true, category: 'history', items };
  }

  async function browsePlaylists() {
    const libPls = await libraryPlaylists();
    const items = libPls.map((pl) => ({
      id: String(pl.id || ''),
      name: (pl.attributes && pl.attributes.name) || null,
      ref: 'library:playlist:' + String(pl.id || ''),
    }));
    return { ok: true, category: 'playlists', items };
  }

  async function browseMoods() {
    const MOODS = [
      ['workout', 'Workout'],
      ['running', 'Running'],
      ['focus', 'Focus'],
      ['sleep', 'Sleep'],
      ['chill', 'Chill'],
      ['party', 'Party'],
      ['road-trip', 'Road Trip'],
      ['relax', 'Relax'],
      ['kids', 'Kids'],
    ];
    return {
      ok: true,
      category: 'moods',
      items: MOODS.map(([slug, name]) => ({ ref: 'mood:' + slug, id: slug, name })),
    };
  }

  async function browse(category) {
    try {
      await ensureStorefrontInfo();
      const parsed = parseParametricCategory(category);
      if (!parsed.ok) return { ok: false, error: parsed.error };
      if (parsed.parametric) return await browseParametric(parsed);
      const cat = parsed.static;
      switch (cat) {
        case 'mixes': return await browseMixes();
        case 'stations': return await browseStations();
        case 'radio': return await browseRadio();
        case 'replay': return await browseReplay();
        case 'charts': return await browseCharts();
        case 'genres': return await browseGenres();
        case 'history': return await browseHistory();
        case 'playlists': return await browsePlaylists();
        case 'moods': return await browseMoods();
        default: return { ok: false, error: 'unknown_category: ' + cat };
      }
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 3. play(params)
  // ---------------------------------------------------------------------------

  const MOOD_QUERIES = {
    workout: 'workout',
    focus: 'focus',
    sleep: 'sleep',
    party: 'party',
    'road-trip': 'road trip',
    running: 'running',
    relax: 'relax',
    kids: 'kids',
    sad: 'sad',
    happy: 'happy',
    chill: 'chill',
  };

  /** Resolve a free-text id/query to a concrete Apple id (numeric or prefixed). */
  async function resolveEntityId(kind, query) {
    const s = String(query || '').trim();
    if (!s) return null;
    if (/^(ra\.|pl\.|op-|i\.|o\.)/i.test(s)) return s; // already an Apple-style id
    if (/^\d+$/.test(s)) return s;
    const type = plural(kind);
    try {
      const j = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
        qstr({ term: s, types: type, l: storefrontLang(true), limit: 1 }));
      const rows = (j && j.results && j.results[type] && j.results[type].data) || [];
      return rows.length ? String(rows[0].id) : null;
    } catch (_) {
      return null;
    }
  }

  /** Extract top-song ids from a /v1/me/music-summaries payload (defensively). */
  function extractSummarySongIds(j) {
    const rows = Array.isArray(j && j.data) ? j.data : [];
    for (const entry of rows) {
      const views = (entry && entry.views) || (entry && entry.attributes && entry.attributes.views) || null;
      if (views) {
        const ts = views['top-songs'] || views.topSongs || null;
        const arr = Array.isArray(ts) ? ts : (ts && ts.data) || null;
        if (Array.isArray(arr) && arr.length) {
          return arr.map((x) => (typeof x === 'string' ? x : String((x && x.id) || ''))).filter(Boolean);
        }
      }
      const rel = (entry && entry.relationships &&
        (entry.relationships.songs || entry.relationships['top-songs']) &&
        (entry.relationships.songs || entry.relationships['top-songs']).data) || null;
      if (Array.isArray(rel) && rel.length) {
        return rel.map((x) => String((x && x.id) || '')).filter(Boolean);
      }
    }
    return [];
  }

  /** First non-empty id array from a setQueue payload. */
  function firstIds(payload) {
    if (!payload) return [];
    for (const key of ['songs', 'playlists', 'albums', 'artists', 'stations']) {
      const v = payload[key];
      if (Array.isArray(v) && v.length) return v.map((x) => String(x));
    }
    return [];
  }

  /** Resolve `station:genre:<g>`: a catalog station whose name matches the
   *  genre (exact-name non-live preferred), else an editorial (or first)
   *  playlist. API errors propagate to the caller. */
  async function genreStationPlan(g) {
    const j = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
      qstr({ term: g, types: 'stations,playlists', l: storefrontLang(true), limit: 10 }));
    const results = (j && j.results) || {};
    const stations = (results.stations && results.stations.data) || [];
    const playlists = (results.playlists && results.playlists.data) || [];

    const label = (name) => 'station:genre:' + g + ' — ' + (name || g);

    if (stations.length) {
      // H5: shared normalization so 'R&B'/'Hip-Hop' style station names
      // match genre slugs reliably.
      const norm = normText;
      const nameOf = (x) => String(
        (x && x.attributes && (x.attributes.name || x.attributes.stationName)) || '');
      const want = norm(g);
      const named = stations.filter((x) => (' ' + norm(nameOf(x)) + ' ').includes(' ' + want + ' '));
      const exact = named.filter((x) =>
        [want, want + ' station', want + ' radio'].includes(norm(nameOf(x))));
      const pick = exact.find((x) => !isLiveItem(x))
                || named.find((x) => !isLiveItem(x))
                || named[0];
      if (pick) {
        return { payload: { stations: [String(pick.id)] }, label: label(nameOf(pick)) };
      }
    }
    if (playlists.length) {
      const editorial = playlists.find(
        (x) => x.attributes && x.attributes.playlistType === 'editorial');
      const pick = editorial || playlists[0];
      return {
        payload: { playlists: [String(pick.id)] },
        label: label((pick.attributes && pick.attributes.name) || null),
      };
    }
    return null;
  }

  /**
   * Resolve a canonical, language-agnostic ref to a setQueue plan.
   * Returns { payload, label, autoplay?, libraryPlaylist? } or null.
   */
  async function resolveRef(ref) {
    const s = String(ref || '').trim();
    if (!s) return null;
    const ci = s.indexOf(':');
    if (ci < 0) return null;
    const head = s.slice(0, ci).toLowerCase();
    const rest = s.slice(ci + 1);

    switch (head) {
      case 'mix': {
        let slug = rest.toLowerCase();
        if (slug === 'favorites') slug = 'essentials';
        const b = await browse('mixes');
        const hit = (b.items || []).find((x) => x.ref === 'mix:' + slug);
        if (!hit) return null;
        return { payload: { playlists: [hit.id] }, label: 'mix:' + slug + ' — ' + (hit.name || hit.id) };
      }

      case 'station': {
        if (rest === 'personal' || rest === 'discovery') {
          const b = await browse('stations');
          const hit = (b.items || []).find((x) => x.ref === 'station:' + rest);
          if (!hit) return null;
          return { payload: { stations: [hit.id] }, label: 'station:' + rest };
        }
        if (rest.startsWith('genre:')) {
          const g = rest.slice('genre:'.length).trim();
          if (!g) return null;
          return await genreStationPlan(g);
        }
        if (rest.startsWith('artist:') || rest.startsWith('song:')) {
          const isArtist = rest.startsWith('artist:');
          const kind = isArtist ? 'artists' : 'songs';
          const q = rest.slice(isArtist ? 'artist:'.length : 'song:'.length);
          const id = await resolveEntityId(kind, q);
          if (!id) return null;
          if (isArtist) {
            try {
              const j = await apiFetch('/v1/catalog/' + storefrontId() + '/artists/' +
                encodeURIComponent(id) + '/station');
              const stId = j && j.data && j.data[0] && j.data[0].id;
              if (stId) return { payload: { stations: [String(stId)] }, label: 'station:artist:' + id };
            } catch (_) { /* fallback below */ }
            try {
              const j2 = await apiFetch('/v1/catalog/' + storefrontId() + '/artists/' +
                encodeURIComponent(id) + '/view/top-songs' + qstr({ l: storefrontLang(true) }));
              const ids = (Array.isArray(j2 && j2.data) ? j2.data : [])
                .map((x) => String(x.id)).filter(Boolean);
              if (ids.length) {
                return { payload: { songs: ids }, autoplay: true, label: 'station:artist:' + id + ' (top songs)' };
              }
            } catch (_) { /* ignore */ }
            return null;
          }
          // song
          try {
            const j = await apiFetch('/v1/catalog/' + storefrontId() + '/songs/' +
              encodeURIComponent(id) + qstr({ include: 'station' }));
            const stId = j && j.data && j.data[0] && j.data[0].relationships &&
              j.data[0].relationships.station && j.data[0].relationships.station.data &&
              j.data[0].relationships.station.data[0] && j.data[0].relationships.station.data[0].id;
            if (stId) return { payload: { stations: [String(stId)] }, label: 'station:song:' + id };
          } catch (_) { /* fallback below */ }
          return { payload: { songs: [String(id)] }, autoplay: true, label: 'station:song:' + id + ' (song + autoplay)' };
        }
        return null;
      }

      case 'radio': {
        const b = await browse('radio');
        let hit = (b.items || []).find((x) => x.ref === 'radio:' + rest);
        if (!hit) hit = (b.items || []).find((x) => slugify(x.name) === slugify(rest));
        if (!hit) return null;
        return { payload: { stations: [hit.id] }, label: hit.ref };
      }

      case 'replay': {
        const b = await browse('replay');
        if (rest === 'latest') {
          const withYear = (b.items || []).filter((x) => x.year);
          if (withYear.length) {
            const best = withYear.slice().sort((x, y) => Number(y.year) - Number(x.year))[0];
            return { payload: { playlists: [best.id] }, label: 'replay:' + best.year };
          }
          // Fallback: latest music summaries -> top songs.
          try {
            const j = await apiFetch('/v1/me/music-summaries' +
              qstr({ 'filter[year]': 'latest', views: 'top-songs' }));
            const ids = extractSummarySongIds(j);
            if (ids.length) return { payload: { songs: ids }, autoplay: true, label: 'replay:latest (summaries)' };
          } catch (_) { /* ignore */ }
          return null;
        }
        if (/^20\d{2}$/.test(rest)) {
          const hit = (b.items || []).find((x) => x.year === rest);
          if (!hit) return null;
          return { payload: { playlists: [hit.id] }, label: 'replay:' + rest };
        }
        if (rest === 'all-time') {
          const hit = (b.items || []).find((x) => x.ref === 'replay:all-time');
          if (!hit) return null;
          return { payload: { playlists: [hit.id] }, label: 'replay:all-time' };
        }
        return null;
      }

      case 'chart': {
        const ci2 = rest.indexOf(':');
        const sub = ci2 < 0 ? rest : rest.slice(0, ci2);
        const arg = ci2 < 0 ? '' : rest.slice(ci2 + 1);

        if (sub === 'top100') {
          if (arg === 'global') {
            const b = await browse('charts');
            const hit = (b.items || []).find((x) =>
              x.type === 'playlists' &&
              (/daily global top charts|top 100|global top/i.test(String(x.chart || '')) ||
               /top 100/i.test(String(x.name || ''))));
            const id = hit ? hit.id : 'pl.d25f5d1181894928af76c85c967f8f31';
            return { payload: { playlists: [id] }, label: 'chart:top100:global' };
          }
          if (arg === 'country') {
            const b = await browse('charts');
            const hit = (b.items || []).find((x) =>
              /most[- ]?played/i.test(String(x.chart || '')) || /most[- ]?played/i.test(String(x.name || '')));
            if (hit && hit.type === 'playlists') {
              return { payload: { playlists: [hit.id] }, label: 'chart:top100:country' };
            }
            try {
              const j = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
                qstr({ term: 'most played', types: 'playlists', l: 'en-US', limit: 5 }));
              const rows = (j && j.results && j.results.playlists && j.results.playlists.data) || [];
              if (rows.length) return { payload: { playlists: [String(rows[0].id)] }, label: 'chart:top100:country (search)' };
            } catch (_) { /* ignore */ }
            if (hit) return { payload: { songs: [hit.id] }, label: 'chart:top100:country' };
            return null;
          }
        }

        if (sub === 'city') {
          if (!arg) return null;
          const b = await browse('charts');
          const city = arg.toLowerCase();
          const matching = (b.items || []).filter((x) =>
            String(x.chart || '').toLowerCase().includes(city) ||
            String(x.name || '').toLowerCase().includes(city));
          if (!matching.length) return null;
          const pl = matching.find((x) => x.type === 'playlists');
          if (pl) return { payload: { playlists: [pl.id] }, label: 'chart:city:' + arg };
          const songIds = matching.filter((x) => x.type === 'songs').map((x) => x.id);
          if (songIds.length) return { payload: { songs: songIds }, label: 'chart:city:' + arg };
          return null;
        }

        if (sub === 'genre') {
          if (!arg) return null;
          let gid = arg;
          if (!/^\d+$/.test(gid)) {
            const g = await browse('genres');
            const lower = gid.toLowerCase();
            const hit = (g.items || []).find((x) => String(x.name || '').toLowerCase() === lower) ||
                        (g.items || []).find((x) => String(x.name || '').toLowerCase().includes(lower));
            if (!hit) return null;
            gid = hit.id;
          }
          const j = await apiFetch('/v1/catalog/' + storefrontId() + '/charts' +
            qstr({ types: 'songs,playlists', with: 'dailyGlobalTopCharts', genre: gid, l: storefrontLang(true), limit: 20 }));
          const flat = flattenChartJson(j);
          const pl = flat.find((x) => x.type === 'playlists');
          if (pl) return { payload: { playlists: [pl.id] }, label: 'chart:genre:' + arg };
          const songIds = flat.filter((x) => x.type === 'songs').map((x) => x.id);
          if (songIds.length) return { payload: { songs: songIds }, label: 'chart:genre:' + arg };
          return null;
        }
        return null;
      }

      case 'history': {
        switch (rest) {
          case 'recent-tracks': {
            const j = await apiFetch('/v1/me/recent/played/tracks' + qstr({ limit: 30 }));
            const ids = (Array.isArray(j && j.data) ? j.data : []).map((x) => String(x.id)).filter(Boolean);
            if (!ids.length) return null;
            return { payload: { songs: ids }, autoplay: true, label: 'history:recent-tracks' };
          }
          case 'recent': {
            const j = await apiFetch('/v1/me/recent/played' + qstr({ limit: 10 }));
            const first = Array.isArray(j && j.data) ? j.data[0] : null;
            if (!first) return null;
            const t = String(first.type || '').toLowerCase();
            const key = plural(t);
            if (!SING_TO_PLURAL[t]) return null;
            return { payload: { [key]: [String(first.id)] }, label: 'history:recent' };
          }
          case 'heavy-rotation': {
            const j = await apiFetch('/v1/me/history/heavy-rotation' + qstr({ limit: 10 }));
            const rows = Array.isArray(j && j.data) ? j.data : [];
            // Route the top-ranked item by its own type instead of merging
            // playlists, albums, stations and songs into one mixed payload.
            const first = rows.find((r) => r && String(r.id || ''));
            if (!first) return null;
            const t = String(first.type || '').toLowerCase();
            const ppKind = String((first.attributes && first.attributes.playParams && first.attributes.playParams.kind) || '').toLowerCase();
            const label = 'history:heavy-rotation — ' +
              ((first.attributes && first.attributes.name) || String(first.id || ''));
            if (t === 'library-playlists') {
              return { libraryPlaylist: first, label };
            }
            if (t === 'playlists' || ppKind === 'playlist') {
              return { payload: { playlists: [String(first.id)] }, label };
            }
            if (t === 'albums' || t === 'library-albums' || ppKind === 'album') {
              return { payload: { albums: [String(first.id)] }, label };
            }
            if (t === 'stations') {
              return { payload: { stations: [String(first.id)] }, label };
            }
            // songs / library-songs: gather every song in the rotation.
            const songIds = [];
            for (const r of rows) {
              if (!r) continue;
              const rt = String(r.type || '').toLowerCase();
              const rKind = String((r.attributes && r.attributes.playParams && r.attributes.playParams.kind) || '').toLowerCase();
              const rid = (rt === 'library-songs')
                ? (trackCatalogId(r) || String(r.id || ''))
                : String(r.id || '');
              if ((rt === 'songs' || rt === 'library-songs' || rKind === 'song') && rid) {
                songIds.push(rid);
              }
            }
            if (!songIds.length) {
              return { payload: { songs: [String(first.id)] }, autoplay: true, label };
            }
            return { payload: { songs: songIds }, autoplay: true, label };
          }
          case 'recently-added': {
            const j = await apiFetch('/v1/me/library/recently-added' + qstr({ limit: 20 }));
            const rows = Array.isArray(j && j.data) ? j.data : [];
            const payload = { songs: [], albums: [], playlists: [] };
            for (const r of rows) {
              const t = String((r && r.type) || '').toLowerCase();
              if (t === 'songs' || t === 'library-songs') {
                const cid = trackCatalogId(r);
                if (cid) payload.songs.push(cid);
              } else if (t === 'albums') {
                const id = String((r && r.id) || '');
                if (id) payload.albums.push(id);
              } else if (t === 'playlists') {
                const id = String((r && r.attributes && r.attributes.playParams && r.attributes.playParams.globalId) ||
                                 (r && r.id) || '');
                if (id) payload.playlists.push(id);
              }
            }
            const cleaned = {};
            for (const [k, v] of Object.entries(payload)) if (v.length) cleaned[k] = v;
            if (!Object.keys(cleaned).length) return null;
            return { payload: cleaned, autoplay: cleaned.songs ? true : false, label: 'history:recently-added' };
          }
          default:
            return null;
        }
      }

      case 'mood': {
        const q = MOOD_QUERIES[rest.toLowerCase()];
        if (!q) return null;
        const j = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
          qstr({ term: q, types: 'playlists,stations', l: storefrontLang(true), limit: 10 }));
        const pls = (j && j.results && j.results.playlists && j.results.playlists.data) || [];
        const stns = (j && j.results && j.results.stations && j.results.stations.data) || [];
        const editorial = pls.find((x) => x.attributes && x.attributes.playlistType === 'editorial');
        const pick = editorial || pls[0];
        if (pick) {
          return {
            payload: { playlists: [String(pick.id)] },
            label: 'mood:' + rest + ' — ' + ((pick.attributes && pick.attributes.name) || q),
          };
        }
        if (stns.length) return { payload: { stations: [String(stns[0].id)] }, label: 'mood:' + rest };
        return null;
      }

      case 'catalog':
      case 'library': {
        const ci2 = rest.indexOf(':');
        if (ci2 < 0) return null;
        const t = rest.slice(0, ci2).toLowerCase();
        const id = rest.slice(ci2 + 1);
        if (!id || !SING_TO_PLURAL[t]) return null;
        return { payload: { [plural(t)]: [id] }, label: ref };
      }

      default:
        return null;
    }
  }

  // -- Library playlist playback (50 up front, background top-up to 2000) ------

  async function fetchPlaylistTrackIds(plId, startOffset, maxTotal) {
    const out = [];
    const seen = new Set();
    let offset = Math.max(0, startOffset | 0);
    const limit = 50;
    while (out.length < maxTotal) {
      const j = await apiFetch('/v1/me/library/playlists/' + encodeURIComponent(plId) + '/tracks' +
        qstr({ l: storefrontLang(true), limit, offset }));
      const rows = Array.isArray(j && j.data) ? j.data : [];
      if (!rows.length) break;
      for (const r of rows) {
        const cid = trackCatalogId(r);
        if (cid && !seen.has(cid)) {
          seen.add(cid);
          out.push(cid);
          if (out.length >= maxTotal) break;
        }
      }
      if (!(j && j.next)) break;
      offset += rows.length;
    }
    return out;
  }

  // Play generation counter: bumped on every play() entry so a background
  // top-up started by a stale play() call never appends to a newer queue.
  let _playGen = 0;

  // Tracks playlists whose background top-up is currently in flight, so two
  // rapid play() calls can never append duplicate overflow tracks via
  // playLater. Errors stay best-effort (ignored) per call site.
  const _topUpInFlight = new Set();

  async function topUpLibraryPlaylist(plId, have, playGen) {
    const key = 'libtracks:' + plId;
    const max = 2000;
    if (have >= max) return cget(key);
    if (_topUpInFlight.has(plId)) return cget(key);
    _topUpInFlight.add(plId);
    try {
      const more = await fetchPlaylistTrackIds(plId, have, max);
      if (more.length) {
        const existing = Array.isArray(cget(key)) ? cget(key) : [];
        const existingSet = new Set(existing);
        const uniqueNew = more.filter((id) => !existingSet.has(id));
        cset(key, dedupe([...existing, ...more]), TTL.libTracks);
        // Extend the live player queue so the overflow tracks actually play —
        // only while this play() generation is current and there are
        // genuinely new ids (no duplicates across rapid play() calls).
        if (playGen === _playGen && uniqueNew.length > 0) {
          const mk = getMk();
          if (mk && typeof mk.playLater === 'function') {
            try { await mk.playLater({ songs: uniqueNew }); } catch (_) { /* ignore */ }
          }
        }
      }
    } catch (_) { /* background best-effort */ }
    finally {
      _topUpInFlight.delete(plId);
    }
    return cget(key);
  }

  async function runLibraryPlaylist(mk, pl, opts = {}) {
    const plId = String(pl.id);
    const key = 'libtracks:' + plId;

    let ids = cget(key);
    if (!Array.isArray(ids) || !ids.length) {
      ids = await fetchPlaylistTrackIds(plId, 0, 50); // first 50 tracks immediately
      if (ids.length) cset(key, ids, TTL.libTracks); // TTL 10 min
    }
    if (!ids.length) return { ok: false, error: 'empty_playlist', playlist: plId };

    let arr = ids.slice(0, 50);
    if (opts.shuffle) fisherYates(arr);

    if ('autoplayEnabled' in mk) {
      try { mk.autoplayEnabled = true; } catch (_) { /* ignore */ }
    }
    // M2/M4: queue without autoplay, apply shuffleMode BEFORE track 1 starts
    // (Fisher–Yates already permuted the array, so driver shuffle stays off),
    // then start playback bounded by a 5s race; waitPlaying decides success.
    await mk.setQueue(Object.assign({ startPlaying: false }, { songs: arr }));
    if (mk && 'shuffleMode' in mk) {
      try { mk.shuffleMode = 0; } catch (_) { /* ignore */ }
    }
    await Promise.race([
      Promise.resolve(mk.play()).catch(() => {}),
      sleep(5000),
    ]);
    const started = await waitPlaying(mk, 4500);
    if (!started) {
      try { Promise.resolve(mk.stop()).catch(() => {}); } catch (_) { /* ignore */ }
      return { ok: false, error: 'playback_failed', label: opts.label || ('playlist: ' + ((pl.attributes && pl.attributes.name) || plId)) };
    }
    const preview = previewOnlyResult(mk);
    if (preview) return preview;

    // Background top-up up to 2000 tracks (cache TTL 10 min); the play
    // generation travels with the call so stale top-ups never extend a queue.
    if (ids.length < 2000) topUpLibraryPlaylist(plId, ids.length, opts.playGen).catch(() => {});

    return playResult(mk, opts.label || ('playlist: ' + ((pl.attributes && pl.attributes.name) || plId)));
  }

  // -- Free query -------------------------------------------------------------

  /** Library-only search via /v1/me/library/search (needs a Music-User-Token). */
  async function resolveLibraryQuery(term, lim) {
    const j = await apiFetch('/v1/me/library/search' +
      qstr({ term, types: 'library-songs,library-albums,library-playlists,library-artists', l: storefrontLang(true), limit: lim }));
    const results = (j && j.results) || {};

    const pick = (type) => {
      const rows = (results[type] && results[type].data) || [];
      return rows.length ? rows[0] : null;
    };

    let row = null;
    let rowType = null;
    for (const t of ['library-playlists', 'library-songs', 'library-albums', 'library-artists']) {
      const r = pick(t);
      if (r) { row = r; rowType = t; break; }
    }
    if (!row) return null;

    const id = String(row.id || '');
    const name = (row.attributes && row.attributes.name) || term;

    if (rowType === 'library-playlists') {
      // Play library playlists by their tracks (fetched locally).
      return { libraryPlaylist: { id, attributes: { name } }, label: 'search: ' + name };
    }
    if (rowType === 'library-songs') {
      const cid = trackCatalogId(row);
      return { payload: { songs: [cid || id] }, autoplay: true, label: 'search: ' + name };
    }
    if (rowType === 'library-albums') return { payload: { albums: [id] }, label: 'search: ' + name };
    if (rowType === 'library-artists') {
      // setQueue cannot take bare artist ids: fetch the artist's top songs
      // (fallback: their albums) and play those instead.
      let songIds = [];
      try {
        const j2 = await apiFetch('/v1/me/library/artists/' + encodeURIComponent(id) + '/songs' +
          qstr({ l: storefrontLang(true), limit: 50 }));
        songIds = (Array.isArray(j2 && j2.data) ? j2.data : [])
          .map((x) => trackCatalogId(x) || String((x && x.id) || ''))
          .filter(Boolean);
      } catch (_) { /* fallback below */ }
      if (!songIds.length) {
        try {
          const j3 = await apiFetch('/v1/me/library/artists/' + encodeURIComponent(id) + '/albums' +
            qstr({ l: storefrontLang(true), limit: 10 }));
          const albums = (Array.isArray(j3 && j3.data) ? j3.data : []).map((x) => String((x && x.id) || '')).filter(Boolean);
          if (albums.length) return { payload: { albums }, label: 'search: ' + name };
        } catch (_) { /* give up */ }
        return null;
      }
      return { payload: { songs: songIds }, autoplay: true, label: 'search: ' + name };
    }
    return null;
  }

  // ---------------------------------------------------------------------------
  // 2-wave ranked facet query resolution
  // ---------------------------------------------------------------------------

  const ERA_ALIASES = {
    '2000s': ['2000s', '00s', '2000'],
    '2010s': ['2010s', '10s', '2010'],
    '2020s': ['2020s', '20s', '2020'],
    '90s': ['90s', '1990s'],
    '80s': ['80s', '1980s'],
    '70s': ['70s', '1970s'],
    '60s': ['60s', '1960s'],
    '50s': ['50s', '1950s'],
  };

  /** Normalize for matching: lowercase, [-_/&]+ -> space, collapse spaces. */
  function normText(s) {
    return String(s || '')
      .toLowerCase()
      .replace(/[-_/&]+/g, ' ')
      .replace(/\s+/g, ' ')
      .trim();
  }

  function escRe(s) {
    return String(s).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  }

  /** H5: 'r-n-b' -> ['r n b','r&b','rnb'], 'kids' -> ['kids','children'],
   *  'hip-hop' -> ['hip hop','hip-hop'] — every variant normalized. */
  function wordVariants(word) {
    const flat = normText(word);
    const out = new Set();
    const add = (v) => { const n = normText(v); if (n) out.add(n); };
    add(flat);
    if (flat === 'r n b' || flat === 'rnb' || flat === 'r b') {
      add('r n b'); add('r&b'); add('rnb');
    }
    if (flat === 'hip hop') {
      add('hip hop'); add('hip-hop');
    }
    if (flat === 'kids' || flat === 'children') {
      add('kids'); add('children');
    }
    return [...out];
  }

  /** H5: Unicode-aware word-boundary match on normalized text. */
  function wordHit(text, word) {
    const hay = normText(text);
    if (!hay) return false;
    return wordVariants(word).some((v) =>
      new RegExp('(?<![\\p{L}\\p{N}])' + escRe(v) + '(?![\\p{L}\\p{N}])', 'iu').test(hay));
  }

  function candidateMatchText(it) {
    const a = (it && it.attributes) || {};
    const en = a.editorialNotes || {};
    const genreNames = (((it.relationships && it.relationships.genres && it.relationships.genres.data) || [])
      .map((g) => (g.attributes && g.attributes.name) || ''))
      .filter(Boolean);
    // M12: attributes.genreNames is another genre source Apple attaches.
    return [a.name, en.short, en.standard, a.curatorName,
            Array.isArray(a.genreNames) ? a.genreNames.join(' ') : '']
      .concat(genreNames)
      .map((x) => String(x || '')).join(' ').toLowerCase();
  }

  function scoreFacetCandidate(it, facets, kind) {
    const text = candidateMatchText(it);
    const a = (it && it.attributes) || {};
    const requested = [];
    if (facets.genre) requested.push(facets.genre);
    if (facets.era) {
      const e = String(facets.era).toLowerCase();
      requested.push(ERA_ALIASES[e] || [e]);
    }
    if (facets.mood) requested.push(facets.mood);
    if (facets.region) requested.push(facets.region);

    let matchedFacets = 0;
    for (const val of requested) {
      const words = Array.isArray(val) ? val : [val];
      if (words.some((w) => wordHit(text, String(w)))) matchedFacets += 1;
    }

    let score = matchedFacets * 30;
    const curatorName = String(a.curatorName || '');
    const isEditorial = a.playlistType === 'editorial' || /apple music/i.test(curatorName);
    if (it.type === 'playlists' && isEditorial) score += 40;

    const stationRequested = !!(facets && facets.stationRequested);
    if (it.type === 'stations' && stationRequested) score += 25 + (isLiveItem(it) ? 0 : 10);
    if (it.type === 'playlists' && !stationRequested && (!kind || kind === 'playlist')) score += 25;

    if ((it.type === 'songs' || it.type === 'albums') && requested.length >= 2 && matchedFacets < 2) {
      score -= 50; // partial-facet penalty: one-hit songs must not win
    }

    return { score, matchedFacets, requestedFacets: requested.length, isEditorial };
  }

  /** H2: rank candidates by matchedFacets (DESC) first; ties broken by
   *  container preference (stationRequested: stations > playlists > others;
   *  else when !kind || kind === 'playlist': playlists > stations > albums >
   *  songs), then isEditorial (DESC), then score (DESC). */
  function rankFacetCandidates(list, facets, kind) {
    const stationRequested = !!(facets && facets.stationRequested);
    const rank = (it) => {
      const t = String((it && it.type) || '').toLowerCase();
      if (stationRequested) {
        if (t === 'stations') return 0;
        if (t === 'playlists') return 1;
        return 2;
      }
      if (!kind || kind === 'playlist') {
        if (t === 'playlists') return 0;
        if (t === 'stations') return 1;
        if (t === 'albums') return 2;
        if (t === 'songs') return 3;
        return 4;
      }
      return 0;
    };
    return list.slice().sort((a, b) =>
      (b.matchedFacets - a.matchedFacets) ||
      (rank(a.item) - rank(b.item)) ||
      ((b.isEditorial ? 1 : 0) - (a.isEditorial ? 1 : 0)) ||
      (b.score - a.score));
  }

  /** H2/M7: shared acceptance check — the FIRST accepted candidate wins,
   *  not just the top-scoring one. */
  function facetAccepted(c) {
    if (c.requestedFacets >= 2) {
      return c.matchedFacets >= c.requestedFacets;
    }
    if (c.requestedFacets === 1) return c.matchedFacets >= 1;
    return c.score > 0;
  }

  /** setQueue plan for a scored candidate (library check for playlists). */
  async function facetCandidatePlan(it) {
    const id = String(it.id || '');
    const name = (it.attributes && it.attributes.name) || id;
    if (it.type === 'playlists') {
      // M10: a library API error must never kill a playable catalog winner.
      const libPls = await libraryPlaylists().catch(() => []);
      const gid = String((it.attributes && it.attributes.playParams && it.attributes.playParams.globalId) || id);
      const lib = libPls.find((pl) =>
        String(pl.id) === id ||
        String((pl.attributes && pl.attributes.playParams && pl.attributes.playParams.globalId) || '') === gid ||
        String((pl.attributes && pl.attributes.name) || '').toLowerCase() === name.toLowerCase());
      if (lib) return { libraryPlaylist: lib, label: name };
      return { payload: { playlists: [id] }, label: name };
    }
    if (it.type === 'stations') return { payload: { stations: [id] }, label: name };
    if (it.type === 'songs') return { payload: { songs: [id] }, autoplay: true, label: name };
    if (it.type === 'albums') return { payload: { albums: [id] }, label: name };
    return null;
  }

  async function resolveFacetQuery(p) {
    const kind = p.kind ? String(p.kind).toLowerCase() : null;
    const facets = (p.facets && typeof p.facets === 'object') ? p.facets : null;
    // P1-1: container-only facet requests (playlist / radio) must never
    // settle on a lone song or album: every wave and the plain-search
    // fallback are restricted to the requested container type.
    const kindNorm = kind === 'radio' ? 'station' : kind;
    const stationIntent = kindNorm === 'station' ||
      (!kind && !!(facets && facets.stationRequested));
    const containerOnly = kindNorm === 'playlist' || stationIntent;
    const containerTypes = kindNorm === 'playlist' ? 'playlists' : 'stations';
    const terms = (Array.isArray(p.queries) && p.queries.length > 0)
      ? p.queries.map((t) => String(t || '').trim()).filter(Boolean).slice(0, 5)
      : [String(p.query || '').trim()].filter(Boolean);
    if (!terms.length) return null;

    // Wave 1: up to 5 terms in parallel, dedupe by (row type, id), score vs
    // facets. Track rejections: if EVERY request rejected, rethrow the first
    // error instead of silently reporting no_results (H4).
    const lang = storefrontLang(true);
    const settled = await Promise.all(terms.map((term) =>
      apiFetch('/v1/catalog/' + storefrontId() + '/search' +
        qstr({ term, types: containerOnly ? containerTypes : 'playlists,stations,songs,albums', with: 'topResults', limit: 10, l: lang }))
        .then((j) => ({ ok: true, j }))
        .catch((e) => ({ ok: false, e }))));
    const failures = settled.filter((s) => !s.ok);
    if (failures.length === settled.length) throw failures[0].e;
    const responses = settled.filter((s) => s.ok).map((s) => s.j);

    const seen = new Set();
    const candidates = [];
    for (const j of responses) {
      const results = (j && j.results) || {};
      for (const [type, group] of Object.entries(results)) {
        const rows = Array.isArray(group && group.data) ? group.data : [];
        for (const r of rows) {
          if (!r) continue;
          // P1-1: container-only requests keep only the requested container
          // type — lone songs/albums (and topResults stragglers) are dropped.
          const rowType = String(r.type || type).toLowerCase();
          if (containerOnly && rowType !== containerTypes) continue;
          // Dedupe by the row's OWN type so topResults rows do not duplicate
          // the same playlist/album already listed under its typed group.
          const key = rowType + ':' + String(r.id || '');
          if (seen.has(key)) continue;
          seen.add(key);
          candidates.push(r);
        }
      }
    }

    // H2: rank by matchedFacets first (ties: container preference, then
    // editorial, then score) and take the FIRST accepted candidate, not just
    // the top-scoring one.
    const scored = rankFacetCandidates(
      candidates.map((it) => Object.assign({ item: it }, scoreFacetCandidate(it, facets || {}, kind))),
      facets, kind);
    const original = normText(terms[terms.length - 1]);
    const exact = candidates.find((it) => normText(it.attributes && it.attributes.name) === original);
    if (exact) {
      const plan = await facetCandidatePlan(exact);
      if (plan) return plan;
    }
    for (const c of scored) {
      if (!facetAccepted(c)) continue;
      const plan = await facetCandidatePlan(c.item);
      if (plan) return plan;
    }

    // Wave 2: localized genre search + genre charts, then a genre station.
    if (facets && facets.genre) {
      const gl = await lookupGenre(facets.genre);
      const locTag = localLangTag();
      if (gl && gl.localName && locTag && normGenre(gl.localName) !== normGenre(facets.genre)) {
        // M7: region belongs in the localized term too.
        const term2 = [facets.region, gl.localName, facets.era, facets.mood].filter(Boolean).join(' ');
        try {
          const j2 = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
            qstr({ term: term2, l: locTag, types: containerOnly ? containerTypes : 'playlists,stations,songs', limit: 10 }));
          const results2 = (j2 && j2.results) || {};
          const rows2 = [];
          for (const [type2, group] of Object.entries(results2)) {
            const arr = Array.isArray(group && group.data) ? group.data : [];
            for (const r of arr) {
              // P1-1: container-only filter for the localized wave too.
              if (containerOnly && String((r && r.type) || type2).toLowerCase() !== containerTypes) continue;
              rows2.push(r);
            }
          }
          const scored2 = rows2
            .map((it) => {
              const s = scoreFacetCandidate(it, facets, kind);
              // P1-3: the localized genre name is an ALTERNATIVE spelling of
              // the same genre slot, never a second match — count it only
              // when the EN genre form did not already hit, so one slot is
              // counted once.
              const text = candidateMatchText(it);
              const enHit = !!facets.genre && wordHit(text, facets.genre);
              if (!enHit && wordHit(text, gl.localName)) {
                s.matchedFacets += 1;
                s.score += 30;
              }
              return Object.assign({ item: it }, s);
            });
          // M7: same ranking + acceptance as Wave 1.
          const sorted2 = rankFacetCandidates(scored2, facets, kind);
          for (const c of sorted2) {
            if (!facetAccepted(c)) continue;
            const plan = await facetCandidatePlan(c.item);
            if (plan) return plan;
          }
        } catch (_) { /* best-effort */ }
      }

      const genreOnly = !facets.region && !facets.era && !facets.mood;
      if (gl && gl.id && genreOnly && !stationIntent) {
        try {
          // P1-1: container-only requests ask the charts for containers
          // only — a playlist/radio facet never falls back to lone songs.
          const j3 = await apiFetch('/v1/catalog/' + storefrontId() + '/charts' +
            qstr({ types: containerOnly ? 'playlists' : 'playlists,songs', genre: gl.id, l: storefrontLang(true), limit: 15 }));
          const flat = flattenChartJson(j3);
          const pl = flat.find((x) => x.type === 'playlists');
          if (pl) {
            return { payload: { playlists: [pl.id] }, label: 'genre: ' + facets.genre + ' — ' + (pl.name || gl.id) };
          }
          if (!containerOnly) {
            const songIds = flat.filter((x) => x.type === 'songs').map((x) => x.id).filter(Boolean);
            if (songIds.length) {
              return { payload: { songs: songIds }, autoplay: true, label: 'genre: ' + facets.genre };
            }
          }
        } catch (_) { /* best-effort */ }
      }

      // Final safe fallback: a genre station — never an unrelated Top 100.
      const station = genreOnly && kindNorm !== 'playlist' ? await genreStationPlan(facets.genre) : null;
      if (station && (!stationIntent || (station.payload && station.payload.stations))) return station;
    }

    // H4: last resort — a plain search on the original query text (last
    // element of p.queries, else p.query) so the original query is never
    // dropped entirely.
    // P1-1/P1-2: the fallback term is the LAST element of p.queries — the
    // original string, guaranteed last by build_queries — so region/era are
    // never lost; container-only requests pass their resolved kind so the
    // plain search stays on the requested container type.
    const fallbackTerm = (Array.isArray(p.queries) && p.queries.length)
      ? String(p.queries[p.queries.length - 1] || '').trim()
      : String(p.query || '').trim();
    const fallbackKind = containerOnly
      ? (kindNorm === 'playlist' ? 'playlist' : 'station')
      : kind;
    if (fallbackTerm && !facets) {
      try {
        const plan = await resolveQuery({ query: fallbackTerm, kind: fallbackKind });
        if (plan) return plan;
      } catch (_) { /* ignore */ }
    }
    return null;
  }

  async function resolveQuery(p) {
    const term = String(p.query || '').trim();
    const kind = p.kind ? String(p.kind).toLowerCase() : null;
    // P1-1: 'radio' is not a catalog resource type — map it to 'station'
    // so the container-only fallback keeps the correct type.
    const kindResolved = kind === 'radio' ? 'station' : kind;
    const lim = Math.min(Math.max(Number(p.limit) || 10, 1), 25);

    if (kind === 'library') {
      return await resolveLibraryQuery(term, lim);
    }

    // Multi-query / faceted requests go through the 2-wave ranked resolver.
    if ((Array.isArray(p.queries) && p.queries.length > 0) || (p.facets && typeof p.facets === 'object')) {
      return await resolveFacetQuery(p);
    }

    // Version hints (live / acoustic / remix / instrumental) steer both the
    // query term and candidate scoring below.
    const version = p.version ? String(p.version).toLowerCase().trim() : null;
    const vwords = version ? version.split(/[^a-z0-9]+/).filter((w) => w.length > 2) : [];
    const types = kindResolved ? plural(kindResolved) : 'songs,albums,playlists,artists,stations';
    const searchTerm = vwords.length ? (term + ' ' + version) : term;

    const j = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
      qstr({ term: searchTerm, types, l: storefrontLang(true), limit: lim }));
    const results = (j && j.results) || {};

    const escRe = (s) => String(s).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const matchesVersion = (row) => {
      const hay = String((row && row.attributes && row.attributes.name) || '').toLowerCase();
      // Word-boundary match so "Alive"/"Olive" never false-match "live".
      return vwords.some((w) => new RegExp('\\b' + escRe(w) + '\\b', 'i').test(hay));
    };

    const pick = (type) => {
      const rows = (results[type] && results[type].data) || [];
      if (!rows.length) return null;
      if (vwords.length) {
        const hit = rows.find(matchesVersion);
        if (hit) return hit;
      }
      return rows[0];
    };

    let row = null;
    let rowType = null;
    if (kindResolved) {
      const t = plural(kindResolved);
      row = pick(t);
      rowType = t;
    } else {
      for (const t of ['songs', 'playlists', 'albums', 'artists', 'stations']) {
        const r = pick(t);
        if (r) { row = r; rowType = t; break; }
      }
    }
    if (!row) return null;

    const id = String(row.id || '');
    const name = (row.attributes && row.attributes.name) || term;

    if (rowType === 'playlists') {
      // Library playlist (including Favourite Songs)? Load tracks locally.
      const libPls = await libraryPlaylists();
      const gid = String((row.attributes && row.attributes.playParams && row.attributes.playParams.globalId) || id);
      const lib = libPls.find((pl) =>
        String(pl.id) === id ||
        String((pl.attributes && pl.attributes.playParams && pl.attributes.playParams.globalId) || '') === gid ||
        String((pl.attributes && pl.attributes.name) || '').toLowerCase() === name.toLowerCase());
      if (lib) return { libraryPlaylist: lib, label: 'search: ' + name };
      return { payload: { playlists: [id] }, label: 'search: ' + name };
    }

    if (rowType === 'songs') {
      return { payload: { songs: [id] }, autoplay: true, label: 'search: ' + name };
    }
    if (rowType === 'albums') return { payload: { albums: [id] }, label: 'search: ' + name };
    if (rowType === 'stations') return { payload: { stations: [id] }, label: 'search: ' + name };
    if (rowType === 'artists') {
      try {
        const j2 = await apiFetch('/v1/catalog/' + storefrontId() + '/artists/' +
          encodeURIComponent(id) + '/station');
        const stId = j2 && j2.data && j2.data[0] && j2.data[0].id;
        if (stId) return { payload: { stations: [String(stId)] }, label: 'search: ' + name + ' (station)' };
      } catch (_) { /* fallback below */ }
      return { payload: { artists: [id] }, label: 'search: ' + name };
    }
    return null;
  }

  async function favouriteSongsPlan() {
    const libPls = await libraryPlaylists();
    const hit = libPls.find((pl) =>
      /favourite songs|favorite songs/i.test(String((pl.attributes && pl.attributes.name) || '')));
    return hit ? { libraryPlaylist: hit, label: 'Favourite Songs' } : null;
  }

  async function runPlan(mk, plan, p, playGen) {
    if (plan.libraryPlaylist) {
      return await runLibraryPlaylist(mk, plan.libraryPlaylist, {
        shuffle: !!p.shuffle,
        label: plan.label,
        playGen,
      });
    }

    // Clone arrays so shuffling never mutates cached plans.
    const payload = {};
    for (const [k, v] of Object.entries(plan.payload || {})) {
      payload[k] = Array.isArray(v) ? v.slice() : v;
    }

    // A single-container play (one playlist/album/station/artist) cannot be
    // shuffled by permuting a 1-element array: drive the player's shuffleMode
    // instead (1 = on; 0 also clears stale shuffle state). Multi-song arrays
    // are still shuffled with Fisher–Yates.
    const wantShuffle = !!p.shuffle;
    const containerOnly =
      ['playlists', 'albums', 'artists', 'stations'].some(
        (key) => Array.isArray(payload[key]) && payload[key].length === 1) &&
      !(Array.isArray(payload.songs) && payload.songs.length > 1);
    if (!containerOnly && wantShuffle) {
      for (const key of Object.keys(payload)) {
        if (Array.isArray(payload[key])) fisherYates(payload[key]);
      }
    }

    const singleSong = Array.isArray(payload.songs) && payload.songs.length === 1;
    if ((plan.autoplay || singleSong) && 'autoplayEnabled' in mk) {
      try { mk.autoplayEnabled = true; } catch (_) { /* ignore */ }
    }

    // M2/M4: queue without autoplay, apply shuffleMode BEFORE track 1 starts
    // (1 only for driver-shuffled single containers; 0 when the array was
    // already Fisher–Yates permuted or shuffle is off), then start playback
    // bounded by a 5s race; waitPlaying decides success.
    await mk.setQueue(Object.assign({ startPlaying: false }, payload));
    if (mk && 'shuffleMode' in mk) {
      try { mk.shuffleMode = (containerOnly && wantShuffle) ? 1 : 0; } catch (_) { /* ignore */ }
    }
    await Promise.race([
      Promise.resolve(mk.play()).catch(() => {}),
      sleep(5000),
    ]);
    const started = await waitPlaying(mk, 4500);
    if (!started) {
      try { Promise.resolve(mk.stop()).catch(() => {}); } catch (_) { /* ignore */ }
      return { ok: false, error: 'playback_failed', label: plan.label };
    }
    const preview = previewOnlyResult(mk);
    if (preview) return preview;
    return playResult(mk, plan.label);
  }

  async function play(params = {}) {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };
      const p = params || {};
      // M3: bump the generation counter FIRST — before any await — so a
      // stale background top-up can never append to this call's queue.
      _playGen += 1;
      const myGen = _playGen;
      await ensureStorefrontInfo();

      // resumeOrFav without a query: resume, else Favourite Songs.
      if (p.resumeOrFav && !p.query && !p.ref) {
        if (mk.nowPlayingItem) {
          mk.play();
          const st = await state();
          return Object.assign({ resumed: true }, st);
        }
        const plan = await favouriteSongsPlan();
        if (!plan) return { ok: false, error: 'favourite_songs_not_found' };
        return await runPlan(mk, plan, p, myGen);
      }

      let plan = null;
      if (p.ref) {
        plan = await resolveRef(String(p.ref));
        if (!plan) return { ok: false, error: 'ref_not_found', ref: p.ref };
      } else if (p.query || (Array.isArray(p.queries) && p.queries.length > 0) || (p.facets && typeof p.facets === 'object')) {
        plan = await resolveQuery(p);
        if (!plan) {
          return { ok: false, error: 'no_results', query: p.query || (Array.isArray(p.queries) ? p.queries[0] : null) };
        }
      } else {
        return { ok: false, error: 'usage: play({ ref } | { query, kind?, shuffle?, version?, resumeOrFav? })' };
      }
      return await runPlan(mk, plan, p, myGen);
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 4. control(action, params)
  // ---------------------------------------------------------------------------

  function seekTo(mk, seconds) {
    if (typeof mk.seekToTime === 'function') { mk.seekToTime(seconds); return; }
    if (typeof mk.seek === 'function') { mk.seek(seconds); return; }
    try { mk.currentTime = seconds; } catch (_) { /* ignore */ }
  }

  function shuffleEnum(on) {
    const E = W.MusicKit && W.MusicKit.ShuffleMode;
    if (on) return (E && E.Songs !== undefined) ? E.Songs : 'songs';
    return (E && E.Off !== undefined) ? E.Off : 'off';
  }

  function repeatEnum(kind) {
    const E = W.MusicKit && W.MusicKit.RepeatMode;
    if (kind === 'one') return (E && E.One !== undefined) ? E.One : 'one';
    if (kind === 'all') return (E && E.All !== undefined) ? E.All : 'all';
    return (E && (E.None !== undefined ? E.None : E.Off)) || 'none';
  }

  function applyShuffle(mk, mode) {
    const m = String(mode || 'toggle').toLowerCase();
    const curIsOff = (mk.shuffleMode === 0 || mk.shuffleMode === null || mk.shuffleMode === undefined ||
                      String(mk.shuffleMode).toLowerCase() === 'off' || String(mk.shuffleMode).toLowerCase() === 'none');
    let target;
    if (m === 'toggle') target = shuffleEnum(curIsOff);
    else if (m === 'on' || m === 'songs') target = shuffleEnum(true);
    else if (m === 'off') target = shuffleEnum(false);
    else return mk.shuffleMode;
    try { mk.shuffleMode = target; } catch (_) { /* ignore */ }
    return mk.shuffleMode;
  }

  function applyRepeat(mk, mode) {
    const m = String(mode || 'toggle').toLowerCase();
    const cur = String(mk.repeatMode == null ? '' : mk.repeatMode).toLowerCase();
    let target;
    if (m === 'toggle') {
      if (cur.includes('one')) target = repeatEnum('all');
      else if (cur.includes('all')) target = repeatEnum('none');
      else target = repeatEnum('one');
    } else if (m === 'one') target = repeatEnum('one');
    else if (m === 'all') target = repeatEnum('all');
    else if (m === 'none' || m === 'off') target = repeatEnum('none');
    else return mk.repeatMode;
    try { mk.repeatMode = target; } catch (_) { /* ignore */ }
    return mk.repeatMode;
  }

  function applyAutoplay(mk, mode) {
    if (!('autoplayEnabled' in mk)) return null;
    const m = String(mode || 'toggle').toLowerCase();
    const cur = !!mk.autoplayEnabled;
    let target;
    if (m === 'toggle') target = !cur;
    else if (m === 'on' || m === 'true' || m === '1') target = true;
    else if (m === 'off' || m === 'false' || m === '0') target = false;
    else return mk.autoplayEnabled;
    try { mk.autoplayEnabled = target; } catch (_) { /* ignore */ }
    return mk.autoplayEnabled;
  }

  async function control(action, params) {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };
      const act = String(action || '').toLowerCase();
      const mode = (typeof params === 'string') ? params : ((params && (params.mode ?? params.value)) || 'toggle');

      const live = liveState();
      const liveBlocked = ['next', 'prev', 'seek', 'seek0', 'shuffle', 'repeat'];
      if (live && liveBlocked.includes(act)) return { ok: false, error: 'not_supported_live' };

      switch (act) {
        case 'state':
          return await state();

        case 'pause':
          mk.pause();
          return { ok: true, action: act };

        case 'stop':
          if (typeof mk.stop === 'function') mk.stop();
          else mk.pause();
          return { ok: true, action: act };

        case 'resume':
          if (!mk.isPlaying) mk.play(); // want=true: resume even from pause
          return { ok: true, action: act };

        case 'seek0':
          if (!mk.isPlaying) mk.play();
          seekTo(mk, 0);
          return { ok: true, action: act };

        case 'prev': {
          if (!mk.isPlaying) mk.play();
          const before = (mk.nowPlayingItem && mk.nowPlayingItem.id) || null;
          if (typeof mk.skipToPreviousItem === 'function') mk.skipToPreviousItem();
          await waitItemIdChange(mk, before, 4000);
          return playResult(mk, 'prev');
        }

        case 'next': {
          if (!mk.isPlaying) mk.play();
          const before = (mk.nowPlayingItem && mk.nowPlayingItem.id) || null;
          if (typeof mk.skipToNextItem === 'function') mk.skipToNextItem();
          await waitItemIdChange(mk, before, 4000);
          return playResult(mk, 'next');
        }

        case 'seek': {
          const pp = (typeof params === 'object' && params) ? params : {};
          let target = null;
          if (isNum(pp.position)) target = pp.position;
          else if (isNum(pp.delta)) {
            target = (isNum(mk.currentPlaybackTime) ? mk.currentPlaybackTime : 0) + pp.delta;
          }
          if (target === null) return { ok: false, error: 'seek_requires_delta_or_position' };
          seekTo(mk, Math.max(0, target));
          return { ok: true, action: act, position: target };
        }

        case 'shuffle':
          return { ok: true, action: act, shuffleMode: applyShuffle(mk, mode) };

        case 'repeat':
          return { ok: true, action: act, repeatMode: applyRepeat(mk, mode) };

        case 'autoplay':
          return { ok: true, action: act, autoplayEnabled: applyAutoplay(mk, mode) };

        default:
          return { ok: false, error: 'unknown_action: ' + act };
      }
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 5. queue(limit)
  // ---------------------------------------------------------------------------
  async function queue(limit = 10) {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };

      const items = queueItemsOf(mk);
      const position = queuePositionOf(mk, items);
      const cur = mk.nowPlayingItem || null;
      const lim = Math.max(0, Number(limit) || 10);
      const start = position >= 0 ? position + 1 : 0;

      const upcoming = items.slice(start, start + lim).map((x, i) => ({
        index: start + i,
        id: (x && x.id) || null,
        catalogId: catalogIdOf(x),
        title: itemTitle(x),
        artist: itemArtist(x),
        album: (x && x.attributes && x.attributes.albumName) || null,
      }));

      const curItem = position >= 0 && items[position] ? items[position] : cur;
      const current = curItem ? {
        id: (curItem && curItem.id) || null,
        catalogId: catalogIdOf(curItem),
        title: itemTitle(curItem),
        artist: itemArtist(curItem),
        album: (curItem && curItem.attributes && curItem.attributes.albumName) || null,
      } : null;

      return {
        ok: true,
        position,
        length: queueLengthOf(mk),
        current,
        upcoming,
      };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 6. queueAdd(params)
  // ---------------------------------------------------------------------------
  async function queueAdd(params = {}) {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };
      const p = params || {};
      await ensureStorefrontInfo();
      const position = String(p.position || 'later').toLowerCase() === 'next' ? 'next' : 'later';
      const fn = position === 'next' ? mk.playNext : mk.playLater;
      if (typeof fn !== 'function') return { ok: false, error: 'queue_add_unsupported' };

      let ids = [];
      let label = null;

      if (p.ref) {
        const plan = await resolveRef(String(p.ref));
        if (!plan) return { ok: false, error: 'ref_not_found', ref: p.ref };
        if (plan.libraryPlaylist) {
          ids = await fetchPlaylistTrackIds(String(plan.libraryPlaylist.id), 0, 5);
          label = plan.label;
        } else {
          ids = firstIds(plan.payload);
          label = plan.label;
        }
      } else if (p.query) {
        const j = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
          qstr({ term: String(p.query), types: 'songs', l: storefrontLang(true), limit: 5 }));
        const rows = (j && j.results && j.results.songs && j.results.songs.data) || [];
        if (!rows.length) return { ok: false, error: 'no_results', query: p.query };
        ids = rows.map((x) => String(x.id));
        label = (rows[0].attributes && rows[0].attributes.name) || null;
      } else {
        return { ok: false, error: 'usage: queueAdd({ ref | query, position })' };
      }

      if (!ids.length) return { ok: false, error: 'empty_target' };

      const arg = ids.length === 1 ? ids[0] : { songs: ids };
      try {
        fn.call(mk, arg);
      } catch (_) {
        fn.call(mk, { songs: ids }); // defensive signature fallback
      }
      return { ok: true, position, label, added: ids };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 6b. queueEdit(params) — remove / move / clear queue items
  // ---------------------------------------------------------------------------
  function clearNextManifestIfNeeded(mk, touchedNext) {
    if (!touchedNext) return;
    try {
      if (mk && mk._mediaItemPlayback &&
          typeof mk._mediaItemPlayback.clearNextManifest === 'function') {
        mk._mediaItemPlayback.clearNextManifest();
      }
    } catch (_) { /* best effort */ }
  }

  async function queueEdit(params = {}) {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };
      if (!mk.queue || typeof mk.queue !== 'object') {
        return { ok: false, error: 'queue_edit_unsupported' };
      }
      const p = params || {};
      const op = String(p.op || '').toLowerCase();
      const items = queueItemsOf(mk);
      const position = queuePositionOf(mk, items);
      if (position < 0 && mk.nowPlayingItem) return { ok: false, error: 'position_unknown' };
      const expectedId = String(p.expectedId || p.expected_id || '').trim();
      const matchesExpected = (it) =>
        !expectedId ||
        (it &&
          (String(it.id || '') === expectedId ||
            String(catalogIdOf(it) || '') === expectedId));

      if (op === 'remove') {
        const index = p.index;
        if (!Number.isInteger(index) || index < 0 || index >= items.length) {
          return { ok: false, error: 'index_out_of_range' };
        }
        if (index === position) return { ok: false, error: 'cannot_remove_current_item' };
        if (position >= 0 && index < position) return { ok: false, error: 'cannot_modify_history_item' };
        if (!matchesExpected(items[index])) return { ok: false, error: 'queue_conflict' };
        if (typeof mk.queue.splice !== 'function') return { ok: false, error: 'queue_edit_unsupported' };
        const target = items[index];
        mk.queue.splice(index, 1);
        clearNextManifestIfNeeded(mk, position >= 0 && index === position + 1);
        return {
          ok: true,
          op: 'remove',
          index,
          removed: {
            id: (target && target.id) || null,
            title: itemTitle(target),
            artist: itemArtist(target),
          },
          position: queuePositionOf(mk, queueItemsOf(mk)),
          length: queueLengthOf(mk),
        };
      }

      if (op === 'move') {
        const from = p.from;
        const to = p.to;
        if (!Number.isInteger(from) || !Number.isInteger(to) ||
            from < 0 || from >= items.length || to < 0 || to >= items.length) {
          return { ok: false, error: 'index_out_of_range' };
        }
        if (from === position || to === position) return { ok: false, error: 'cannot_move_current_item' };
        if (position >= 0 && (from < position || to < position)) {
          return { ok: false, error: 'cannot_modify_history_item' };
        }
        if (!matchesExpected(items[from])) return { ok: false, error: 'queue_conflict' };
        if (from === to) {
          return { ok: true, op: 'move', from, to, noop: true, position, length: queueLengthOf(mk) };
        }
        const target = items[from];
        let moved;
        if (typeof mk.queue.spliceQueueItems === 'function') {
          moved = mk.queue.spliceQueueItems(from, 1);
        } else if (typeof mk.queue.splice === 'function') {
          moved = mk.queue.splice(from, 1);
        } else {
          return { ok: false, error: 'queue_edit_unsupported' };
        }
        if (!Array.isArray(moved) || moved.length !== 1) {
          return { ok: false, error: 'queue_move_failed' };
        }
        try {
          if (typeof mk.queue.spliceQueueItems === 'function') {
            mk.queue.spliceQueueItems(to, 0, moved);
          } else {
            mk.queue.splice(to, 0, moved);
          }
        } catch (insertErr) {
          if (queueItemsOf(mk).length === items.length - 1) {
            try {
              if (typeof mk.queue.spliceQueueItems === 'function') {
                mk.queue.spliceQueueItems(from, 0, moved);
              } else {
                mk.queue.splice(from, 0, moved);
              }
            } catch (_) {}
          }
          throw insertErr;
        }
        if (target && target.id) {
          const atTo = queueItemsOf(mk)[to];
          if (!atTo || String(atTo.id || '') !== String(target.id)) {
            return { ok: false, error: 'queue_move_failed' };
          }
        }
        clearNextManifestIfNeeded(mk, position >= 0 && (from === position + 1 || to === position + 1));
        return {
          ok: true,
          op: 'move',
          from,
          to,
          moved: {
            id: (target && target.id) || null,
            title: itemTitle(target),
            artist: itemArtist(target),
          },
          position: queuePositionOf(mk, queueItemsOf(mk)),
          length: queueLengthOf(mk),
        };
      }

      if (op === 'clear') {
        const start = position >= 0 ? position + 1 : 0;
        const cleared = Math.max(0, items.length - start);
        if (typeof mk.queue.clearAfterCurrent === 'function') {
          mk.queue.clearAfterCurrent();
        } else if (typeof mk.queue.splice === 'function') {
          if (cleared > 0) mk.queue.splice(start, cleared);
        } else {
          return { ok: false, error: 'queue_edit_unsupported' };
        }
        clearNextManifestIfNeeded(mk, true);
        return {
          ok: true,
          op: 'clear',
          cleared,
          position: queuePositionOf(mk, queueItemsOf(mk)),
          length: queueLengthOf(mk),
        };
      }

      return { ok: false, error: 'invalid_queue_op' };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 7. rate(value, skipOnDislike)
  // ---------------------------------------------------------------------------
  function ratingTarget(it) {
    if (!it) return null;
    const rawId = String(it.id || '');
    if (/^i\.\d+$/i.test(rawId)) return { kind: 'library-songs', id: rawId };
    const pp = it.attributes && it.attributes.playParams && it.attributes.playParams.id;
    if (pp && /^i\.\d+$/i.test(String(pp))) return { kind: 'library-songs', id: String(pp) };
    const cid = catalogIdOf(it);
    if (cid) return { kind: 'songs', id: cid };
    return null;
  }

  async function rate(value, skipOnDislike = true) {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };
      const item = mk.nowPlayingItem;
      if (!item) return { ok: false, error: 'nothing_playing' };

      // Number('') === 0 and Number(null) === 0 would silently mean "unrate";
      // reject empty inputs explicitly before coercing.
      if (value === null || value === undefined || value === '') {
        return { ok: false, error: 'invalid_rating' };
      }
      const n = Number(value);
      if (![-1, 0, 1].includes(n)) return { ok: false, error: 'invalid_rating' };
      const v = n;

      const target = ratingTarget(item);
      if (!target) return { ok: false, error: 'no_rating_target' };

      const path = '/v1/me/ratings/' + target.kind + '/' + encodeURIComponent(target.id);
      if (v === 0) {
        // Only an explicit 0 removes the rating; 1 and -1 are PUT values.
        await apiFetch(path, { method: 'DELETE' });
      } else {
        await apiFetch(path, { method: 'PUT', body: { type: 'rating', attributes: { value: v } } });
      }

      if (v === -1 && skipOnDislike !== false && typeof mk.skipToNextItem === 'function') {
        mk.skipToNextItem();
      }
      return { ok: true, value: v, target };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 8. libraryAdd(catalogId?)
  // ---------------------------------------------------------------------------
  async function libraryAdd(catalogId) {
    try {
      const mk = getMk();
      const cid = (catalogId !== undefined && catalogId !== null && catalogId !== '')
        ? String(catalogId)
        : (mk ? catalogIdOf(mk.nowPlayingItem) : null);
      if (!cid) return { ok: false, error: 'no_catalog_id' };

      await apiFetch('/v1/me/library' + qstr({ 'ids[songs]': cid }), { method: 'POST' });
      return { ok: true, added: cid };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 9. playlistAdd(playlistNameOrId, catalogId?)
  // ---------------------------------------------------------------------------
  async function playlistAdd(playlistNameOrId, catalogId) {
    try {
      const mk = getMk();
      if (!mk) return { ok: false, error: 'musickit_not_ready' };

      const needle = String(playlistNameOrId || '').trim().toLowerCase();
      if (!needle) return { ok: false, error: 'playlist_required' };

      const libPls = await libraryPlaylists();
      const hit = libPls.find((pl) => {
        const id = String(pl.id || '').toLowerCase();
        const name = String((pl.attributes && pl.attributes.name) || '').toLowerCase();
        const gid = String((pl.attributes && pl.attributes.playParams && pl.attributes.playParams.globalId) || '').toLowerCase();
        return id === needle || name === needle || gid === needle;
      });
      if (!hit) return { ok: false, error: 'playlist_not_found', query: playlistNameOrId };

      const cid = (catalogId !== undefined && catalogId !== null && catalogId !== '')
        ? String(catalogId)
        : catalogIdOf(mk.nowPlayingItem);
      if (!cid) return { ok: false, error: 'no_track' };

      const type = cid.startsWith('i.') ? 'library-songs' : 'songs';
      await apiFetch('/v1/me/library/playlists/' + encodeURIComponent(String(hit.id)) + '/tracks', {
        method: 'POST',
        body: { data: [{ id: cid, type }] },
      });
      return {
        ok: true,
        playlist: { id: hit.id, name: (hit.attributes && hit.attributes.name) || null },
        added: cid,
        type,
      };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // 10. search(query, types, limit)
  // ---------------------------------------------------------------------------
  async function search(query, types = 'songs,albums,playlists,artists,stations', limit = 5) {
    try {
      const term = String(query || '').trim();
      if (!term) return { ok: false, error: 'query_required' };
      const lim = Math.min(Math.max(Number(limit) || 5, 1), 25);
      await ensureStorefrontInfo();

      const j = await apiFetch('/v1/catalog/' + storefrontId() + '/search' +
        qstr({ term, types: String(types || 'songs,albums,playlists,artists,stations'), l: storefrontLang(true), limit: lim }));
      const results = (j && j.results) || {};

      const out = [];
      for (const [type, group] of Object.entries(results)) {
        const rows = Array.isArray(group && group.data) ? group.data : [];
        const sing = PLURAL_TO_SING[type] || type;
        for (const r of rows) {
          const a = (r && r.attributes) || {};
          const directory = CURATOR_KINDS.includes(type);
          out.push({
            ref: directory ? null : 'catalog:' + sing + ':' + String(r.id || ''),
            ...(directory ? { browseRef: 'curator:' + type + ':' + String(r.id || ''), kind: a.curatorKind || a.kind || null } : {}),
            type: sing,
            id: String(r.id || ''),
            name: a.name || null,
            artist: a.artistName || null,
            album: a.albumName || null,
          });
        }
      }
      return { ok: true, query: term, count: out.length, results: out };
    } catch (e) {
      return err(e);
    }
  }

  // ---------------------------------------------------------------------------
  // Session info
  // ---------------------------------------------------------------------------

  /**
   * Account/page session info. Queries /v1/me/storefront and caches
   * accountStorefront/defaultLanguageTag/supportedLanguageTags for the page
   * lifetime (key 'storefront:v1') unless force === true. Never throws.
   */
  async function sessionInfo(force = false) {
    const key = 'storefront:v1';
    let info = force ? null : cget(key);
    if (!info) {
      info = { accountStorefront: null, defaultLanguageTag: null, supportedLanguageTags: [] };
      try {
        const j = await apiFetch('/v1/me/storefront');
        const sf = Array.isArray(j && j.data) ? j.data[0] : null;
        const a = (sf && sf.attributes) || {};
        info = {
          accountStorefront: (sf && sf.id) || null,
          defaultLanguageTag: a.defaultLanguageTag || null,
          supportedLanguageTags: Array.isArray(a.supportedLanguageTags) ? a.supportedLanguageTags : [],
        };
        cset(key, info, 0); // page-lifetime cache (no TTL)
      } catch (_) { /* keep defaults */ }
    }
    const mk = getMk();
    return {
      pageUrl: W.location.href,
      mkStorefront: (function () {
        if (!mk) return null;
        const cc = mk.storefrontCountryCode;
        if (typeof cc === 'string' && /^[a-z]{2}$/i.test(cc)) return cc.toLowerCase();
        const sid = mk.storefrontId;
        if (typeof sid === 'string' && /^[a-z]{2}$/i.test(sid)) return sid.toLowerCase();
        return null;
      })(),
      accountStorefront: info.accountStorefront,
      defaultLanguageTag: info.defaultLanguageTag,
      supportedLanguageTags: info.supportedLanguageTags,
      isAuthorized: !!(mk && mk.isAuthorized),
      previewOnly: !!(mk && mk.previewOnly),
      bitrate: (mk && mk.bitrate) ?? null,
    };
  }

  // ---------------------------------------------------------------------------
  // Export
  // ---------------------------------------------------------------------------
  const api = {
    __loaded: true,
    __hash: W.__tonearm_hash || null,
    __version: W.__tonearm_hash || 'dev',
    _cache,
    state,
    browse,
    play,
    control,
    queue,
    queueAdd,
    queueEdit,
    rate,
    libraryAdd,
    playlistAdd,
    search,
    sessionInfo,
  };

  W.__tonearm = api;
  return api;
})();
