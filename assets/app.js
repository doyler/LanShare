// LanShare frontend. Vanilla JS, no build step.
//
// Safety rules followed throughout:
//  * The DOM is built with createElement/textContent/addEventListener only —
//    never innerHTML or inline handlers — so file names can't inject markup.
//  * Paths are passed to the API as query parameters via URLSearchParams,
//    which encodes them exactly once. Paths are relative ("" = share root).
//  * Every mutating request carries the X-LanShare header (CSRF protection).

'use strict';

import { createHighlighter, langOf } from '/highlight.js';

/** Number of files uploaded in parallel. */
const UPLOAD_CONCURRENCY = 3;
/** Speed is an exponential moving average sampled at this interval. */
const SPEED_SAMPLE_MS = 500;
const SPEED_ALPHA = 0.25;
/** Minimum time between automatic listing refreshes while busy. */
const REFRESH_MIN_INTERVAL_MS = 1000;
/** Wait this long after the last keystroke before filtering. */
const FILTER_DEBOUNCE_MS = 30;
/** Lists up to this long are rendered in full; longer ones only render the visible rows. */
const VIRTUALIZE_ABOVE = 200;
/** Extra rows rendered above and below the viewport. */
const OVERSCAN_ROWS = 10;
/** Keep zip URLs below server/browser URL limits. */
const MAX_ZIP_URL = 60000;
/** Largest file the built-in editor opens. */
const EDIT_MAX_BYTES = 2 * 1024 * 1024;

const SVG_NS = 'http://www.w3.org/2000/svg';
const $ = (id) => document.getElementById(id);

const state = {
  path: '',
  entries: [],
  view: [],
  sort: { key: 'name', dir: 1 },
  filter: '',
  selected: new Set(),
  cursor: null,
  info: { readOnly: false },
  loadToken: 0,
  loaded: false,
};

/** Rows currently in the table: name → { tr, sig }. Bounded by the window size. */
let rowCache = new Map();
/** Rendered window of `state.view` and the measured row height. */
const win = { start: -1, end: -1, rowH: 0, headH: 0, topSpacer: null, bottomSpacer: null };

// ============================================================ utilities

class ApiError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

class CancelError extends Error {
  constructor() {
    super('Cancelled');
  }
}

function joinPath(dir, name) {
  return dir ? `${dir}/${name}` : name;
}

function parentPath(p) {
  const i = p.lastIndexOf('/');
  return i < 0 ? '' : p.slice(0, i);
}

function baseName(p) {
  const i = p.lastIndexOf('/');
  return i < 0 ? p : p.slice(i + 1);
}

/** Build a same-origin URL with properly encoded query parameters. */
function apiUrl(endpoint, params = {}) {
  const sp = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined || v === null) continue;
    if (Array.isArray(v)) v.forEach((x) => sp.append(k, x));
    else sp.set(k, String(v));
  }
  const q = sp.toString();
  return q ? `${endpoint}?${q}` : endpoint;
}

async function readError(res) {
  try {
    const text = await res.text();
    try {
      const j = JSON.parse(text);
      if (j && typeof j.error === 'string') return j.error;
    } catch { /* not JSON */ }
    if (text && text.length < 300) return text;
  } catch { /* ignore */ }
  return `${res.status} ${res.statusText || 'Error'}`;
}

// The passphrase (`--passphrase`) stays in this browser's localStorage and goes
// out in a header, never a cookie: the browser doesn't add a header to a
// cross-site request, so the X-LanShare/Origin checks keep their meaning.
const PASSPHRASE_KEY = 'lanshare.passphrase';

function storedPassphrase() {
  try { return localStorage.getItem(PASSPHRASE_KEY) || ''; } catch { return ''; }
}

function storePassphrase(value) {
  try {
    if (value) localStorage.setItem(PASSPHRASE_KEY, value);
    else localStorage.removeItem(PASSPHRASE_KEY);
  } catch { /* private mode: it just has to be entered again */ }
}

/** `headers` plus the passphrase, when this browser has one. */
function withPassphrase(headers = {}) {
  const p = storedPassphrase();
  if (p) headers['X-LanShare-Passphrase'] = p;
  return headers;
}

let unauthorizedPending = false;

/** A write came back 401: the stored passphrase is wrong or gone. Forget it and lock the UI. */
async function onUnauthorized() {
  if (unauthorizedPending) return;
  unauthorizedPending = true;
  try {
    storePassphrase('');
    await loadInfo();
    toast('Enter the passphrase to make changes.', 'error');
  } finally {
    unauthorizedPending = false;
  }
}

async function api(method, endpoint, { params, json } = {}) {
  const opts = { method, headers: withPassphrase(), cache: 'no-store' };
  if (method !== 'GET' && method !== 'HEAD') opts.headers['X-LanShare'] = '1';
  if (json !== undefined) {
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(json);
  }
  let res;
  try {
    res = await fetch(apiUrl(endpoint, params), opts);
  } catch {
    throw new ApiError(0, 'Network error — is the LanShare server still running?');
  }
  if (!res.ok) {
    if (res.status === 401) onUnauthorized();
    throw new ApiError(res.status, await readError(res));
  }
  const ct = res.headers.get('content-type') || '';
  return ct.includes('application/json') ? res.json() : res.text();
}

const UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
function formatSize(n) {
  if (n === null || n === undefined || !isFinite(n)) return '';
  let i = 0;
  let v = n;
  while (v >= 1024 && i < UNITS.length - 1) {
    v /= 1024;
    i++;
  }
  const digits = i === 0 ? 0 : v < 10 ? 1 : 0;
  return `${v.toFixed(digits)} ${UNITS[i]}`;
}

function formatSpeed(bps) {
  return bps > 0 ? `${formatSize(bps)}/s` : '';
}

function formatDuration(sec) {
  if (!isFinite(sec) || sec < 0) return '';
  sec = Math.round(sec);
  if (sec < 60) return `${sec}s`;
  const m = Math.floor(sec / 60);
  if (m < 60) return `${m}m ${String(sec % 60).padStart(2, '0')}s`;
  const h = Math.floor(m / 60);
  return `${h}h ${String(m % 60).padStart(2, '0')}m`;
}

const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: 'auto' });
const dateFmt = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
const dateYearFmt = new Intl.DateTimeFormat(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
const fullFmt = new Intl.DateTimeFormat(undefined, { dateStyle: 'full', timeStyle: 'medium' });

function formatRelative(ms) {
  if (!ms) return '';
  const diff = (ms - Date.now()) / 1000;
  const abs = Math.abs(diff);
  if (abs < 45) return 'just now';
  if (abs < 3600) return rtf.format(Math.round(diff / 60), 'minute');
  if (abs < 86400) return rtf.format(Math.round(diff / 3600), 'hour');
  if (abs < 7 * 86400) return rtf.format(Math.round(diff / 86400), 'day');
  const d = new Date(ms);
  return d.getFullYear() === new Date().getFullYear() ? dateFmt.format(d) : dateYearFmt.format(d);
}

function formatExact(ms) {
  return ms ? fullFmt.format(new Date(ms)) : '';
}

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k === 'text') e.textContent = v;
    else if (k.startsWith('on') && typeof v === 'function') e.addEventListener(k.slice(2), v);
    else if (k in e && typeof v !== 'string') e[k] = v;
    else e.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    e.append(c);
  }
  return e;
}

function icon(name, cls = '') {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', `icon ${cls}`.trim());
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS(SVG_NS, 'use');
  use.setAttribute('href', `#i-${name}`);
  svg.append(use);
  return svg;
}

function extOf(name) {
  const i = name.lastIndexOf('.');
  return i > 0 ? name.slice(i + 1).toLowerCase() : '';
}

const EXT_KIND = {};
for (const e of 'png jpg jpeg gif webp avif bmp ico heic heif tif tiff svg'.split(' ')) EXT_KIND[e] = 'image';
for (const e of 'mp4 m4v webm mov ogv mkv avi'.split(' ')) EXT_KIND[e] = 'video';
for (const e of 'mp3 wav ogg oga m4a flac aac opus weba'.split(' ')) EXT_KIND[e] = 'audio';
EXT_KIND.pdf = 'pdf';
for (const e of 'zip tar gz tgz bz2 xz 7z rar zst dmg iso'.split(' ')) EXT_KIND[e] = 'archive';
for (const e of ('txt md markdown log csv tsv json xml yaml yml toml ini cfg conf rs py js mjs ts tsx jsx go c h cpp hpp cc ' +
  'java kt swift rb php sh bash zsh ps1 bat sql css scss html htm lua pl r cs vue').split(' ')) EXT_KIND[e] = 'code';

/** Types the browser can display natively (opened in a new tab). */
const PREVIEWABLE = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'bmp', 'ico', 'svg',
  'mp4', 'm4v', 'webm', 'mov', 'ogv', 'mp3', 'wav', 'ogg', 'oga', 'm4a', 'flac', 'aac', 'opus', 'weba',
  'pdf', ...Object.keys(EXT_KIND).filter((k) => EXT_KIND[k] === 'code')]);

function fileIcon(entry) {
  if (entry.kind === 'dir') return icon('folder', 'folder');
  return icon(EXT_KIND[extOf(entry.name)] || 'file');
}

function isPreviewable(name) {
  return PREVIEWABLE.has(extOf(name));
}

/** Text files get the built-in editor. */
function isEditable(entry) {
  return entry.kind === 'file' && EXT_KIND[extOf(entry.name)] === 'code';
}

function downloadUrl(path, inline = false) {
  return apiUrl('/api/download', { path, inline: inline ? 1 : undefined });
}

/** Trigger a native browser download (keeps memory flat and supports resume). */
function triggerDownload(url) {
  const a = el('a', { href: url, download: '' });
  a.hidden = true;
  document.body.append(a);
  a.click();
  a.remove();
}

// ============================================================ toasts

/**
 * `silent`: a visual-only toast, for a message that was announced another way
 * already. It is aria-hidden, so it has no Dismiss button (a keyboard user
 * could focus a control that assistive tech can't see) and just times out.
 * `action` ({label, onClick}) adds a button and keeps the toast longer; don't
 * combine it with `silent`, since a hidden toast must not hold a button.
 */
function toast(message, type = 'info', timeout, { silent = false, action = null } = {}) {
  const t = el('div', silent
    ? { class: `toast ${type}`, 'aria-hidden': 'true' }
    : { class: `toast ${type}`, role: type === 'error' ? 'alert' : 'status' });
  const msg = el('span', { class: 'msg', text: message });
  const remove = () => t.remove();
  t.append(msg);
  if (action) {
    const btn = el('button', { type: 'button', class: 'action', text: action.label });
    btn.addEventListener('click', () => {
      remove();
      action.onClick();
    });
    t.append(btn);
  }
  if (!silent) {
    const close = el('button', { type: 'button', 'aria-label': 'Dismiss' }, icon('x'));
    close.addEventListener('click', remove);
    t.append(close);
  }
  const box = $('toasts');
  box.append(t);
  while (box.children.length > 4) box.firstElementChild.remove();
  setTimeout(remove, timeout ?? (action ? 20000 : type === 'error' ? 9000 : 4500));
}

let liveTimer = 0;
/**
 * Say `message` through the polite live region. Only batch start and finish go
 * through here: per-tick progress would be read out continuously.
 */
function announce(message) {
  const live = $('tr-live');
  clearTimeout(liveTimer);
  live.textContent = ''; // so the same text twice in a row is announced twice
  liveTimer = setTimeout(() => { live.textContent = message; }, 50);
}

function errorMessage(e) {
  if (e instanceof ApiError || e instanceof Error) return e.message;
  return String(e);
}

// ============================================================ dialogs

function openDialog(dlg, onChoice, { cancelValue = 'cancel', focus } = {}) {
  const previous = document.activeElement;
  return new Promise((resolve) => {
    let done = false;
    const finish = (v) => {
      if (done) return;
      const result = onChoice ? onChoice(v) : v;
      if (result === false) return; // validation failed: keep open
      done = true;
      cleanup();
      if (dlg.open) dlg.close();
      // Put focus back where it was so keyboard shortcuts keep working.
      if (previous instanceof HTMLElement && previous.isConnected && previous !== document.body) previous.focus();
      else if (document.activeElement instanceof HTMLElement && dlg.contains(document.activeElement)) document.activeElement.blur();
      resolve(v);
    };
    const onClick = (e) => {
      const b = e.target.closest('[data-choice]');
      if (b && dlg.contains(b)) finish(b.dataset.choice);
    };
    const onCancel = (e) => {
      e.preventDefault();
      finish(cancelValue);
    };
    const cleanup = () => {
      dlg.removeEventListener('click', onClick);
      dlg.removeEventListener('cancel', onCancel);
    };
    dlg.addEventListener('click', onClick);
    dlg.addEventListener('cancel', onCancel);
    dlg.showModal();
    if (focus) focus.focus();
  });
}

async function confirmDialog(title, text, okLabel = 'Delete') {
  $('confirm-title').textContent = title;
  $('confirm-text').textContent = text;
  $('confirm-ok').textContent = okLabel;
  const choice = await openDialog($('confirm-dialog'), null, { focus: $('confirm-ok') });
  return choice === 'ok';
}

function validateName(name) {
  if (!name.trim()) return 'Please enter a name.';
  if (name === '.' || name === '..') return 'That name is not allowed.';
  if (/[/\\]/.test(name)) return 'Names cannot contain / or \\.';
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f]/.test(name)) return 'Names cannot contain control characters.';
  return null;
}

async function promptDialog(title, initial, okLabel) {
  const input = $('prompt-input');
  const err = $('prompt-error');
  $('prompt-title').textContent = title;
  $('prompt-ok').textContent = okLabel;
  input.value = initial;
  err.textContent = '';
  const dlg = $('prompt-dialog');
  const onKey = (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      $('prompt-ok').click();
    }
  };
  input.addEventListener('keydown', onKey);
  const choice = await openDialog(dlg, (v) => {
    if (v !== 'ok') return true;
    const msg = validateName(input.value);
    if (msg) {
      err.textContent = msg;
      return false;
    }
    return true;
  }, { focus: input });
  input.removeEventListener('keydown', onKey);
  if (choice !== 'ok') return null;
  return input.value;
}

function selectStem(input) {
  const v = input.value;
  const dot = v.lastIndexOf('.');
  input.setSelectionRange(0, dot > 0 ? dot : v.length);
}

// ============================================================ routing

function pathFromHash() {
  const h = location.hash.replace(/^#\/?/, '');
  if (!h) return '';
  try {
    return h.split('/').filter((s) => s !== '').map(decodeURIComponent).join('/');
  } catch {
    return '';
  }
}

function hashFor(path) {
  return '#/' + (path ? path.split('/').map(encodeURIComponent).join('/') : '');
}

function navigate(path) {
  const h = hashFor(path);
  if (location.hash === h) loadList(path);
  else location.hash = h; // hashchange → loadList
}

// ============================================================ listing

async function loadList(path, { keepSelection = false, quiet = false } = {}) {
  const token = ++state.loadToken;
  const changedFolder = path !== state.path || !state.loaded;
  const loadingTimer = quiet ? null : setTimeout(() => { $('loading').hidden = false; }, 300);
  try {
    const data = await api('GET', '/api/list', { params: { path } });
    if (token !== state.loadToken) return;
    // A live refresh that found nothing new must not rebuild anything.
    const unchanged = !changedFolder && sameListing(state.entries, data.entries);
    state.path = data.path;
    if (!unchanged) state.entries = data.entries;
    state.loaded = true;
    if (changedFolder) {
      rowCache = new Map();
      state.selected.clear();
      state.cursor = null;
      lastToggled = null; // the range anchor belongs to the folder it was set in
      closeMenu(); // a row menu's actions only carry the entry name, so they'd hit this folder
      state.filter = '';
      $('filter').value = '';
      connectEvents(state.path);
    } else if (keepSelection) {
      const names = new Set(state.entries.map((e) => e.name));
      for (const n of [...state.selected]) if (!names.has(n)) state.selected.delete(n);
      if (state.cursor && !names.has(state.cursor)) state.cursor = null;
    }
    if (!unchanged) render({ top: changedFolder });
    syncEditorWithListing();
  } catch (e) {
    if (token !== state.loadToken) return;
    if ((e.status === 404 || e.status === 400) && path) {
      leaveMissingFolder(path, e);
    } else if (e.status === 404 || e.status === 400) {
      toast(errorMessage(e), 'error');
    } else if (!quiet) {
      toast(`Could not load folder: ${errorMessage(e)}`, 'error');
    }
  } finally {
    if (loadingTimer) clearTimeout(loadingTimer);
    if (token === state.loadToken) $('loading').hidden = true;
  }
}

let leavingFolder = false;

/** `path` is gone (deleted or renamed): go straight to the nearest folder that
 *  still exists, with one toast. Several triggers can fire for one removal (the
 *  server's `gone` event, a refresh that got a 404), so only one runs at a time. */
async function leaveMissingFolder(path, cause) {
  if (leavingFolder) return;
  leavingFolder = true;
  try {
    let reason = cause;
    // With a failure in hand, `path` is already known to be missing.
    let dir = cause ? parentPath(path) : path;
    for (;;) {
      try {
        await api('GET', '/api/list', { params: { path: dir } });
        break;
      } catch (e) {
        if (!dir || (e.status !== 404 && e.status !== 400)) return; // can't tell: leave things alone
        reason = reason ?? e;
        dir = parentPath(dir);
      }
    }
    if (dir === path) {
      scheduleRefresh(); // still there (e.g. a case-only rename)
      return;
    }
    if (pathFromHash() !== path) return; // the user already went elsewhere
    toast(`Folder “${path}” is not available: ${errorMessage(reason)}`, 'error');
    navigate(dir);
  } finally {
    leavingFolder = false;
  }
}

/** Same entries (by name, kind, size and modified time), in any order. */
function sameListing(a, b) {
  if (a.length !== b.length) return false;
  const byName = new Map();
  for (const e of a) byName.set(e.name, e);
  for (const e of b) {
    const o = byName.get(e.name);
    if (!o || o.kind !== e.kind || o.size !== e.size || o.modified !== e.modified) return false;
  }
  return true;
}

let lastRefresh = 0;
let refreshTimer = null;
/** Throttled refresh of the current folder (used for live updates). */
function scheduleRefresh() {
  if (refreshTimer) return;
  const wait = Math.max(0, lastRefresh + REFRESH_MIN_INTERVAL_MS - Date.now());
  refreshTimer = setTimeout(() => {
    refreshTimer = null;
    lastRefresh = Date.now();
    loadList(state.path, { keepSelection: true, quiet: true });
  }, wait);
}

/** Number the entries by name once per listing, so sorting compares integers
 *  instead of calling the (slow) Intl collator ~130k times for 10k entries. */
let rankedEntries = null;
function ensureRanks() {
  if (rankedEntries === state.entries) return;
  const byName = state.entries.slice().sort((a, b) => collator.compare(a.name, b.name));
  byName.forEach((e, i) => { e.rank = i; });
  rankedEntries = state.entries;
}

function sortedView() {
  ensureRanks();
  const { key, dir } = state.sort;
  const f = state.filter.trim().toLowerCase();
  const list = f ? state.entries.filter((e) => e.name.toLowerCase().includes(f)) : state.entries.slice();
  list.sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === 'dir' ? -1 : 1;
    let c = 0;
    if (key === 'size') c = a.size - b.size;
    else if (key === 'modified') c = a.modified - b.modified;
    if (c === 0) c = a.rank - b.rank;
    return c * dir;
  });
  return list;
}

function render({ top = false } = {}) {
  renderCrumbs();
  renderRows({ top });
  renderToolbar();
  document.title = state.path ? `${baseName(state.path)} — LanShare` : 'LanShare';
}

function renderCrumbs() {
  const nav = $('crumbs');
  const parts = state.path ? state.path.split('/') : [];
  const items = [];
  const home = parts.length
    ? el('a', { href: hashFor(''), title: 'Shared folder' }, icon('home'), el('span', { text: 'Home' }))
    : el('span', { class: 'cur' }, icon('home'), el('span', { text: 'Home' }));
  items.push(home);
  let acc = '';
  parts.forEach((p, i) => {
    acc = joinPath(acc, p);
    items.push(el('span', { class: 'sep', text: '/' }));
    if (i === parts.length - 1) items.push(el('span', { class: 'cur', text: p, title: p }));
    else items.push(el('a', { href: hashFor(acc), text: p, title: p }));
  });
  nav.replaceChildren(...items);
}

/**
 * Rebuild the visible rows from the current entries, sort and filter.
 * `top` scrolls back to the first row (sort, filter and folder changes);
 * `fresh` drops the cached rows (their relative times have drifted).
 */
function renderRows({ top = false, fresh = false } = {}) {
  state.view = sortedView();
  const ro = state.info.readOnly;
  if (fresh) rowCache = new Map();
  if (top) $('main').scrollTop = 0;
  win.view = null; // the list itself changed: redo the window even if the range didn't
  renderWindow();

  for (const b of document.querySelectorAll('.sort')) {
    const ind = b.querySelector('.sort-ind');
    ind.textContent = b.dataset.sort === state.sort.key ? (state.sort.dir > 0 ? '▲' : '▼') : '';
  }

  const empty = state.view.length === 0;
  $('empty').hidden = !empty;
  if (empty) {
    if (state.entries.length > 0) {
      $('empty-title').textContent = 'No matches';
      $('empty-sub').textContent = 'Nothing in this folder matches the filter.';
    } else if (ro) {
      $('empty-title').textContent = 'This folder is empty';
      $('empty-sub').textContent = state.info.locked
        ? 'Unlock to make changes.'
        : 'The server is in read-only mode.';
    } else {
      $('empty-title').textContent = 'Drop files here to upload';
      $('empty-sub').textContent = 'or use the Upload buttons above';
    }
  }
  const dirs = state.entries.filter((e) => e.kind === 'dir').length;
  const files = state.entries.length - dirs;
  const bytes = state.entries.reduce((s, e) => s + (e.kind === 'file' ? e.size : 0), 0);
  $('footer-count').textContent =
    `${dirs} folder${dirs === 1 ? '' : 's'}, ${files} file${files === 1 ? '' : 's'} (${formatSize(bytes)})`;
}

/** Spacer row standing in for `px` pixels of rows that are not rendered. */
function spacerRow(which, px) {
  let tr = win[which];
  if (!tr) {
    tr = el('tr', { class: 'spacer', 'aria-hidden': 'true' }, el('td', { colspan: 5 }));
    win[which] = tr;
  }
  tr.firstElementChild.style.setProperty('height', `${px}px`);
  return tr;
}

/**
 * Put the rows around the viewport into the table. Long lists are virtualized:
 * only the visible rows (plus a few spare ones) exist, and a spacer row above
 * and below stands in for the rest, so a 10,000-entry folder costs the same as
 * a 50-entry one. Rows are reused by name while they stay in the window.
 */
function renderWindow(remeasured = false) {
  const view = state.view;
  const n = view.length;
  const main = $('main');
  const virtual = n > VIRTUALIZE_ABOVE;
  if (!win.rowH) win.rowH = window.matchMedia('(max-width: 600px)').matches ? 54 : 42;
  if (!win.headH) win.headH = $('files').tHead.offsetHeight || 38;
  let start = 0;
  let end = n;
  if (virtual) {
    const top = Math.max(0, main.scrollTop - win.headH);
    const height = main.clientHeight || window.innerHeight;
    start = Math.max(0, Math.floor(top / win.rowH) - OVERSCAN_ROWS);
    end = Math.min(n, Math.ceil((top + height) / win.rowH) + OVERSCAN_ROWS);
  }
  if (win.view === view && win.start === start && win.end === end) return;
  win.view = view;
  win.start = start;
  win.end = end;

  const ro = state.info.readOnly;
  const rows = [];
  if (start > 0) rows.push(spacerRow('topSpacer', start * win.rowH));
  const next = new Map();
  for (let i = start; i < end; i++) {
    const entry = view[i];
    const sig = `${entry.kind}|${entry.size}|${entry.modified}|${ro}`;
    let cached = rowCache.get(entry.name);
    if (cached && cached.sig === sig) syncRow(cached.tr);
    else cached = { tr: buildRow(entry, ro), sig };
    next.set(entry.name, cached);
    rows.push(cached.tr);
  }
  if (end < n) rows.push(spacerRow('bottomSpacer', (n - end) * win.rowH));
  rowCache = next;
  const body = $('rows');
  const cur = body.children;
  if (rows.length !== cur.length || rows.some((r, i) => cur[i] !== r)) {
    // replaceChildren() drops focus, even from nodes it puts back.
    const focused = body.contains(document.activeElement) ? document.activeElement : null;
    body.replaceChildren(...rows);
    if (focused) {
      const target = focused.isConnected ? focused : rowFor(state.cursor);
      target?.focus({ preventScroll: true });
    }
  }
  syncTabStop();

  // The real row height depends on CSS (desktop vs. phone): measure it once.
  if (virtual && !remeasured) {
    const h = next.size ? body.children[start > 0 ? 1 : 0].getBoundingClientRect().height : 0;
    if (h > 0 && Math.abs(h - win.rowH) > 0.5) {
      win.rowH = h;
      win.view = null;
      renderWindow(true);
    }
  }
}

function buildRow(entry, ro) {
  const path = joinPath(state.path, entry.name);
  const isDir = entry.kind === 'dir';
  const tr = el('tr', { class: rowClass(entry), tabindex: '-1' });
  tr.dataset.name = entry.name;
  tr.dataset.kind = entry.kind;

  const cb = el('input', { type: 'checkbox', 'aria-label': `Select ${entry.name}` });
  cb.checked = state.selected.has(entry.name);
  cb.addEventListener('click', (e) => {
    e.stopPropagation();
    toggleSelect(entry.name, cb.checked, e.shiftKey);
  });

  let link;
  if (isDir) {
    link = el('a', { class: 'name-link', href: hashFor(path), text: entry.name, title: entry.name });
  } else if (isPreviewable(entry.name)) {
    link = el('a', {
      class: 'name-link', href: downloadUrl(path, true), target: '_blank', rel: 'noopener',
      text: entry.name, title: `${entry.name} — open in a new tab`,
    });
  } else {
    link = el('a', { class: 'name-link', href: downloadUrl(path), download: '', text: entry.name, title: `${entry.name} — download` });
  }
  const metaText = [isDir ? 'Folder' : formatSize(entry.size), formatRelative(entry.modified)].filter(Boolean).join(' · ');
  tr.setAttribute('aria-label', `${entry.name}, ${metaText}`);
  const meta = el('span', { class: 'meta', text: metaText });
  const nameCell = el('td', { class: 'c-name' },
    el('div', { class: 'name-wrap' }, fileIcon(entry), el('div', { class: 'name-text' }, link, meta)));

  const size = el('td', { class: 'c-size', text: isDir ? '—' : formatSize(entry.size), title: isDir ? '' : `${entry.size.toLocaleString()} bytes` });
  const mod = el('td', { class: 'c-mod', text: formatRelative(entry.modified), title: formatExact(entry.modified) });

  const actions = el('div', { class: 'row-actions' },
    el('button', { type: 'button', class: 'icon-btn', title: isDir ? 'Download as zip' : 'Download', 'aria-label': 'Download', onclick: (e) => { e.stopPropagation(); downloadEntries([entry.name]); } }, icon('download')),
    ro || !isEditable(entry) ? null : el('button', { type: 'button', class: 'icon-btn', title: 'Edit', 'aria-label': 'Edit', onclick: (e) => { e.stopPropagation(); editFile(entry.name); } }, icon('edit')),
    ro ? null : el('button', { type: 'button', class: 'icon-btn', title: 'Rename', 'aria-label': 'Rename', onclick: (e) => { e.stopPropagation(); renameEntry(entry.name); } }, icon('pencil')),
    ro ? null : el('button', { type: 'button', class: 'icon-btn danger', title: 'Delete', 'aria-label': 'Delete', onclick: (e) => { e.stopPropagation(); deleteEntries([entry.name]); } }, icon('trash')),
  );
  const more = el('button', {
    type: 'button', class: 'icon-btn more-btn', title: 'More actions', 'aria-label': `More actions for ${entry.name}`, 'aria-haspopup': 'menu',
    onclick: (e) => { e.stopPropagation(); openRowMenu(entry, e.currentTarget); },
  }, icon('more'));

  tr.append(el('td', { class: 'c-sel' }, cb), nameCell, size, mod, el('td', { class: 'c-act' }, actions, more));

  tr.addEventListener('click', (e) => {
    if (e.target.closest('a, button, input')) return;
    if (e.metaKey || e.ctrlKey) {
      toggleSelect(entry.name, !state.selected.has(entry.name), false);
    } else {
      setCursor(entry.name);
    }
  });
  tr.addEventListener('dblclick', (e) => {
    if (e.target.closest('a, button, input')) return;
    openEntry(entry);
  });
  return tr;
}

function rowClass(entry) {
  const c = [];
  if (state.selected.has(entry.name)) c.push('selected');
  if (state.cursor === entry.name) c.push('cursor');
  return c.join(' ');
}

function rowFor(name) {
  for (const tr of $('rows').children) if (tr.dataset.name === name) return tr;
  return null;
}

/** Make a row's selected/cursor look and checkbox match the state. */
function syncRow(tr) {
  const name = tr.dataset.name;
  tr.classList.toggle('selected', state.selected.has(name));
  tr.classList.toggle('cursor', state.cursor === name);
  tr.setAttribute('aria-selected', state.selected.has(name) ? 'true' : 'false');
  const cb = tr.querySelector('input[type=checkbox]');
  if (cb) cb.checked = state.selected.has(name);
}

function refreshRowClasses() {
  for (const tr of $('rows').children) if (tr.dataset.name !== undefined) syncRow(tr);
  syncTabStop();
  renderToolbar();
}

/**
 * Roving tabindex: Tab enters the grid at exactly one row, the cursor row, or
 * the first rendered row when the cursor is unset or scrolled out of the window.
 */
function syncTabStop() {
  const rows = [...$('rows').children].filter((tr) => tr.dataset.name !== undefined);
  const stop = rows.find((tr) => tr.dataset.name === state.cursor) || rows[0];
  for (const tr of rows) tr.tabIndex = tr === stop ? 0 : -1;
}

let lastToggled = null;
function toggleSelect(name, on, range) {
  // A range needs an anchor that is in the current view; without one this is a plain toggle.
  const names = range && lastToggled !== null ? state.view.map((e) => e.name) : null;
  const a = names ? names.indexOf(lastToggled) : -1;
  const b = names ? names.indexOf(name) : -1;
  if (a >= 0 && b >= 0) {
    const [lo, hi] = a < b ? [a, b] : [b, a];
    for (let i = lo; i <= hi; i++) {
      if (on) state.selected.add(names[i]);
      else state.selected.delete(names[i]);
    }
  } else if (on) state.selected.add(name);
  else state.selected.delete(name);
  lastToggled = name;
  state.cursor = name;
  refreshRowClasses();
}

/** Scroll so the row is fully visible (below the sticky header), even if it isn't rendered yet. */
function scrollToRow(name) {
  if (state.view.length <= VIRTUALIZE_ABOVE) {
    rowFor(name)?.scrollIntoView({ block: 'nearest' });
    return;
  }
  const i = state.view.findIndex((e) => e.name === name);
  if (i < 0) return;
  const main = $('main');
  const rowTop = win.headH + i * win.rowH;
  if (rowTop < main.scrollTop + win.headH) main.scrollTop = rowTop - win.headH;
  else if (rowTop + win.rowH > main.scrollTop + main.clientHeight) main.scrollTop = rowTop + win.rowH - main.clientHeight;
  renderWindow();
}

/** Move the cursor; `focus` also moves DOM focus to the row, so screen readers announce it. */
function setCursor(name, scroll = false, focus = false) {
  state.cursor = name;
  if (scroll) scrollToRow(name);
  refreshRowClasses();
  if (focus) rowFor(name)?.focus({ preventScroll: true });
}

function selectAll(on) {
  if (on) state.view.forEach((e) => state.selected.add(e.name));
  else state.selected.clear();
  refreshRowClasses();
}

function renderToolbar() {
  const n = state.selected.size;
  const ro = state.info.readOnly;
  $('btn-download').disabled = n === 0;
  $('btn-delete').disabled = n === 0 || ro;
  $('btn-trash').hidden = !trashEnabled();
  for (const id of ['btn-upload', 'btn-upload-folder', 'btn-mkdir', 'btn-newfile']) $(id).disabled = ro;
  $('selection-info').textContent = n ? `${n} selected` : '';
  const all = $('select-all');
  const visible = state.view.length;
  const selVisible = state.view.filter((e) => state.selected.has(e.name)).length;
  all.checked = visible > 0 && selVisible === visible;
  all.indeterminate = selVisible > 0 && selVisible < visible;
}

function openEntry(entry) {
  const path = joinPath(state.path, entry.name);
  if (entry.kind === 'dir') navigate(path);
  else if (isPreviewable(entry.name)) window.open(downloadUrl(path, true), '_blank', 'noopener');
  else triggerDownload(downloadUrl(path));
}

// ============================================================ row menu (touch)

function closeMenu() {
  const m = $('menu');
  if (!m.hidden) {
    m.hidden = true;
    m.replaceChildren();
  }
}

function openRowMenu(entry, anchor) {
  const m = $('menu');
  const ro = state.info.readOnly;
  const path = joinPath(state.path, entry.name);
  const item = (ic, label, fn, cls) => el('button', {
    type: 'button', role: 'menuitem', class: cls,
    onclick: () => { closeMenu(); fn(); },
  }, icon(ic), el('span', { text: label }));
  const items = [];
  if (entry.kind === 'dir') items.push(item('folder', 'Open', () => navigate(path)));
  else if (isPreviewable(entry.name)) items.push(item('open', 'Open in new tab', () => openEntry(entry)));
  items.push(item('download', entry.kind === 'dir' ? 'Download as zip' : 'Download', () => downloadEntries([entry.name])));
  items.push(item('check', state.selected.has(entry.name) ? 'Deselect' : 'Select', () => toggleSelect(entry.name, !state.selected.has(entry.name), false)));
  if (!ro) {
    if (isEditable(entry)) items.push(item('edit', 'Edit', () => editFile(entry.name)));
    items.push(item('pencil', 'Rename', () => renameEntry(entry.name)));
    items.push(item('trash', 'Delete', () => deleteEntries([entry.name]), 'danger'));
  }
  m.replaceChildren(...items);
  m.hidden = false;
  const r = anchor.getBoundingClientRect();
  const mw = m.offsetWidth;
  const mh = m.offsetHeight;
  let left = Math.min(r.right - mw, window.innerWidth - mw - 8);
  left = Math.max(8, left);
  let top = r.bottom + 4;
  if (top + mh > window.innerHeight - 8) top = Math.max(8, r.top - mh - 4);
  m.style.setProperty('left', `${left}px`);
  m.style.setProperty('top', `${top}px`);
  m.firstElementChild?.focus();
}

// ============================================================ actions

function downloadEntries(names) {
  if (names.length === 0) return;
  if (names.length === 1) {
    const e = state.entries.find((x) => x.name === names[0]);
    const path = joinPath(state.path, names[0]);
    if (e && e.kind === 'file') {
      triggerDownload(downloadUrl(path));
      return;
    }
    triggerDownload(apiUrl('/api/zip', { path }));
    return;
  }
  // Everything in the folder selected: zip the folder itself (nicer name, short URL).
  const allSelected = !state.filter && names.length === state.entries.length;
  const url = allSelected
    ? apiUrl('/api/zip', { path: state.path })
    : apiUrl('/api/zip', { path: names.map((n) => joinPath(state.path, n)) });
  if (url.length > MAX_ZIP_URL) {
    toast('Too many items selected for one zip. Select fewer items or download the whole folder.', 'error');
    return;
  }
  triggerDownload(url);
}

// Rename, New folder and Delete wait for a dialog, and the view can move to another
// folder meanwhile (a hash change, or the `gone` event sending us to the parent).
// Each pins the folder it was asked in before its first `await` and builds every
// path from that, and only touches selection/cursor if that folder is still shown.

async function renameEntry(name) {
  if (state.info.readOnly) return;
  const dir = state.path;
  const input = $('prompt-input');
  const p = promptDialog(`Rename “${name}”`, name, 'Rename');
  selectStem(input);
  const newName = await p;
  if (newName === null || newName === name) return;
  try {
    await api('POST', '/api/rename', { json: { from: joinPath(dir, name), to: joinPath(dir, newName) } });
    toast(`Renamed to “${newName}”`, 'success');
    if (state.path === dir) {
      if (state.selected.delete(name)) state.selected.add(newName);
      state.cursor = newName;
    }
  } catch (e) {
    toast(`Rename failed: ${errorMessage(e)}`, 'error');
  }
  loadList(state.path, { keepSelection: true });
}

async function newFolder() {
  if (state.info.readOnly) return;
  const dir = state.path;
  const name = await promptDialog('New folder', '', 'Create');
  if (name === null) return;
  try {
    await api('POST', '/api/mkdir', { json: { path: joinPath(dir, name) } });
    if (state.path === dir) state.cursor = name;
  } catch (e) {
    toast(`Could not create folder: ${errorMessage(e)}`, 'error');
  }
  loadList(state.path, { keepSelection: true });
}

async function deleteEntries(names) {
  if (state.info.readOnly || names.length === 0) return;
  const dir = state.path;
  const entries = names.map((n) => state.entries.find((e) => e.name === n)).filter(Boolean);
  const dirs = entries.filter((e) => e.kind === 'dir');
  let files = entries.length - dirs.length;
  let subDirs = 0;
  let bytes = entries.filter((e) => e.kind === 'file').reduce((s, e) => s + e.size, 0);
  let countFailed = false;
  if (dirs.length) {
    const counts = await Promise.all(dirs.map((d) =>
      api('GET', '/api/count', { params: { path: joinPath(dir, d.name) } }).catch(() => null)));
    for (const c of counts) {
      if (!c) { countFailed = true; continue; }
      files += c.files;
      subDirs += c.dirs;
      bytes += c.bytes;
    }
  }
  const trashDays = state.info.trashDays || 0;
  const tail = trashDays > 0
    ? `It stays in the trash for ${trashDays} day${trashDays === 1 ? '' : 's'}.`
    : 'This cannot be undone.';
  let title;
  let text;
  if (entries.length === 1 && dirs.length === 0) {
    title = `Delete “${entries[0].name}”?`;
    text = `${formatSize(bytes)}. ${tail}`;
  } else if (entries.length === 1) {
    title = `Delete folder “${entries[0].name}”?`;
    text = `It contains ${files.toLocaleString()} file${files === 1 ? '' : 's'}` +
      (subDirs ? ` in ${subDirs.toLocaleString()} subfolder${subDirs === 1 ? '' : 's'}` : '') +
      ` (${formatSize(bytes)}). ${tail}`;
  } else {
    title = `Delete ${entries.length} items?`;
    text = `This deletes ${files.toLocaleString()} file${files === 1 ? '' : 's'}` +
      (dirs.length + subDirs ? ` and ${(dirs.length + subDirs).toLocaleString()} folder${dirs.length + subDirs === 1 ? '' : 's'}` : '') +
      ` (${formatSize(bytes)}). ${tail}`;
  }
  if (countFailed) text += ' (Some folder sizes could not be determined.)';
  if (!(await confirmDialog(title, text, 'Delete'))) return;

  let ok = 0;
  const errors = [];
  const trashed = [];
  for (const e of entries) {
    const path = joinPath(dir, e.name);
    try {
      let res;
      try {
        res = await api('DELETE', '/api/item', { params: { path } });
      } catch (err) {
        // The trash can't take it (a mount point inside the share): the one
        // way out is to delete it for good, which is the user's call.
        if (!(err instanceof ApiError) || err.status !== 409 || trashDays === 0) throw err;
        const again = await confirmDialog(`Delete “${e.name}” permanently?`,
          `${errorMessage(err)} It will be gone for good.`, 'Delete permanently');
        if (!again) throw err;
        res = await api('DELETE', '/api/item', { params: { path, permanent: '1' } });
      }
      ok++;
      if (res && res.trash) trashed.push(res.trash);
      if (state.path === dir) state.selected.delete(e.name);
    } catch (err) {
      errors.push(`${e.name}: ${errorMessage(err)}`);
    }
  }
  const undo = trashed.length
    ? { action: { label: 'Undo', onClick: () => undoDelete(trashed) } }
    : {};
  if (errors.length) toast(`Deleted ${ok}, failed ${errors.length} — ${errors[0]}`, 'error', undefined, undo);
  else toast(ok === 1 ? `Deleted “${entries[0].name}”` : `Deleted ${ok} items`, 'success', undefined, undo);
  loadList(state.path, { keepSelection: true });
}

/** Put trashed items back (the Undo of a delete). */
async function undoDelete(ids) {
  let ok = 0;
  let last = '';
  const errors = [];
  for (const id of ids) {
    try {
      const res = await api('POST', '/api/trash/restore', { json: { id } });
      ok++;
      last = baseName(res.path);
    } catch (err) {
      errors.push(errorMessage(err));
    }
  }
  if (errors.length) toast(`Restored ${ok}, failed ${errors.length} — ${errors[0]}`, 'error');
  else toast(ok === 1 ? `Restored “${last}”` : `Restored ${ok} items`, 'success');
  loadList(state.path, { keepSelection: true });
}

// ============================================================ trash

// Under `--trash-days 0` the trash is off for new deletes, but entries an
// earlier run left in it stay reachable until the last one is gone.
function trashEnabled() {
  return !state.info.readOnly
    && ((state.info.trashDays || 0) > 0 || (state.info.trashCount || 0) > 0);
}

function renderTrash(entries) {
  const list = $('trash-list');
  const days = state.info.trashDays || 0;
  $('trash-note').textContent = days > 0
    ? `Deleted items, and the old versions of files that were replaced by an upload or a save, are kept for ${days} day${days === 1 ? '' : 's'}, then removed for good.`
    : 'The trash is off, so new deletes are permanent. These items stay until you restore or delete them.';
  if (entries.length === 0) {
    list.replaceChildren(el('li', { class: 'trash-empty', text: 'The trash is empty.' }));
    return;
  }
  list.replaceChildren(...entries.map((t) => {
    const from = parentPath(t.path);
    const meta = [
      from ? `from ${from}` : 'from the shared folder',
      el('span', { title: formatExact(t.deletedAt * 1000), text: `deleted ${formatRelative(t.deletedAt * 1000)}` }),
      t.isDir ? 'folder' : formatSize(t.size),
    ];
    const info = el('div', { class: 'trash-info' },
      el('div', { class: 'trash-name', text: t.name, title: t.name }),
      el('div', { class: 'trash-meta' }, ...meta.flatMap((m, i) => (i ? [' · ', m] : [m]))));
    const actions = el('div', { class: 'trash-actions' },
      el('button', { type: 'button', class: 'btn small', 'data-act': 'restore', text: 'Restore', 'aria-label': `Restore ${t.name}` }),
      el('button', { type: 'button', class: 'btn small danger', 'data-act': 'remove', text: 'Delete permanently', 'aria-label': `Delete ${t.name} permanently` }));
    return el('li', { 'data-id': t.id, 'data-name': t.name }, info, actions);
  }));
}

async function loadTrash() {
  try {
    const { entries } = await api('GET', '/api/trash');
    renderTrash(entries);
    loadInfo(); // the toolbar button follows the count
  } catch (e) {
    $('trash-list').replaceChildren(el('li', { class: 'trash-empty', text: `Could not load the trash: ${errorMessage(e)}` }));
  }
}

async function openTrash() {
  if (!trashEnabled()) return;
  $('trash-list').replaceChildren();
  loadTrash();
  await openDialog($('trash-dialog'), null, { cancelValue: 'close', focus: $('trash-close') });
}

async function onTrashClick(ev) {
  const btn = ev.target.closest('button[data-act]');
  if (!btn) return;
  const li = btn.closest('li');
  const { id, name } = li.dataset;
  btn.disabled = true;
  try {
    if (btn.dataset.act === 'restore') {
      const res = await api('POST', '/api/trash/restore', { json: { id } });
      toast(`Restored “${baseName(res.path)}”`, 'success');
      loadList(state.path, { keepSelection: true });
    } else {
      const sure = await confirmDialog(`Delete “${name}” permanently?`,
        'It will be gone for good. This cannot be undone.', 'Delete permanently');
      if (!sure) return;
      await api('DELETE', '/api/trash/item', { params: { id } });
      toast(`Deleted “${name}” permanently`, 'success');
    }
  } catch (e) {
    toast(errorMessage(e), 'error');
  } finally {
    btn.disabled = false;
  }
  await loadTrash();
  const next = $('trash-list').querySelector('button[data-act]') || $('trash-close');
  if ($('trash-dialog').open) next.focus();
}

// ============================================================ upload sources

/** Read all entries of a directory: readEntries() returns batches (~100). */
function readAllEntries(dirEntry) {
  const reader = dirEntry.createReader();
  const all = [];
  return new Promise((resolve, reject) => {
    const next = () => reader.readEntries((batch) => {
      if (batch.length === 0) resolve(all);
      else {
        all.push(...batch);
        next();
      }
    }, reject);
    next();
  });
}

function entryFile(fileEntry) {
  return new Promise((resolve, reject) => fileEntry.file(resolve, reject));
}

// ------------------------------------------------------------ ignored names
//
// Folder drops and picks skip folders with these names, below the folder the
// user chose (a file with such a name is kept): a project's `node_modules` or `.venv` is thousands of tiny files that are
// regenerable anyway. Only the browser UI does this; the API never filters.
// The list comes from the server (`ignoreNames` in /api/info): the defaults
// plus the host's `--ignore` names, or only those with `--no-default-ignore`.
// It is read from `state.info` on every call, since loadInfo replaces it, and
// it is empty (nothing skipped) until the first /api/info response arrives.
// The defaults stay conservative: `target`, `build`, `dist` and `venv` have
// too many legitimate uses.

function isIgnoredName(name) {
  return (state.info.ignoreNames || []).includes(name);
}

/**
 * The part of `rel` (a picked file's path, root folder first) up to its first
 * ignored folder below the root, or '' when nothing is ignored. A root that is
 * itself ignored was picked on purpose, so nothing below it is. The last
 * segment is the file itself, so its name is never matched.
 */
function ignoredPrefix(rel) {
  const parts = rel.split('/');
  if (isIgnoredName(parts[0])) return '';
  const i = parts.findIndex((p, k) => k > 0 && k < parts.length - 1 && isIgnoredName(p));
  return i < 0 ? '' : parts.slice(0, i + 1).join('/');
}

/**
 * What a drop or pick left out, for the summary and "Upload anyway":
 * `names` of the ignored items, how many (`count`), and `load()`, which yields
 * `{list, emptyDirs, errors}` ready for enqueueUploads. Null when nothing was.
 * `used` makes the action single-use.
 */
function ignoredGroup(names, destDir, load) {
  if (names.length === 0) return null;
  return { names: [...new Set(names)], count: names.length, destDir, load, used: false };
}

function ignoredText(groups) {
  const names = [...new Set(groups.flatMap((g) => g.names))].sort();
  const count = groups.reduce((n, g) => n + g.count, 0);
  return `${count} ignored (${names.join(', ')})`;
}

function ignoredAction(groups) {
  return { label: 'Upload anyway', onClick: () => uploadIgnored(groups) };
}

/** Say what was ignored when no upload batch is there to carry it in its summary. */
function showIgnored(group) {
  toast(ignoredText([group]), 'info', undefined, { action: ignoredAction([group]) });
}

async function uploadIgnored(groups) {
  const todo = groups.filter((g) => !g.used);
  for (const g of todo) g.used = true;
  setTransfersBusyHint(true);
  try {
    for (const g of todo) {
      const res = await g.load();
      if (res.errors.length) toast(`Some items could not be read: ${res.errors[0]}`, 'error');
      await enqueueUploads(res.list, res.emptyDirs, g.destDir);
    }
  } catch (err) {
    toast(`Upload failed: ${errorMessage(err)}`, 'error');
  } finally {
    setTransfersBusyHint(false);
  }
}

/**
 * Walk dropped FileSystemEntry objects, given as `{entry, prefix}` roots.
 * Returns {files:[{file, rel}], emptyDirs:[rel], errors:[], ignored:[{entry, prefix}]}.
 * Folders with an ignored name below a root are pruned before readEntries(), so
 * such a subtree is never traversed (files with that name are kept); `ignored` has their roots, ready to walk again with
 * `prune: false`. An ignored name at the root itself is kept, with its subtree.
 */
async function walkEntries(roots, { prune = true } = {}) {
  const out = { files: [], emptyDirs: [], errors: [], ignored: [] };
  const stack = roots.map((r) => ({ ...r, prune: prune && !isIgnoredName(r.entry.name) }));
  while (stack.length) {
    const { entry, prefix, prune: pruning } = stack.pop();
    const rel = prefix + entry.name;
    try {
      if (entry.isFile) {
        out.files.push({ file: await entryFile(entry), rel });
      } else if (entry.isDirectory) {
        const children = await readAllEntries(entry);
        if (children.length === 0) out.emptyDirs.push(rel);
        for (let i = children.length - 1; i >= 0; i--) {
          const child = { entry: children[i], prefix: `${rel}/` };
          if (pruning && child.entry.isDirectory && isIgnoredName(child.entry.name)) out.ignored.push(child);
          else stack.push({ ...child, prune: pruning });
        }
      }
    } catch (e) {
      out.errors.push(`${rel}: ${errorMessage(e)}`);
    }
  }
  out.files.sort((a, b) => collator.compare(a.rel, b.rel));
  return out;
}

async function handleDrop(dt, destDir) {
  // Grab entries synchronously: the DataTransfer is emptied after the event.
  const items = dt.items ? [...dt.items].filter((i) => i.kind === 'file') : [];
  const entries = items.map((i) => (i.webkitGetAsEntry ? i.webkitGetAsEntry() : null));
  const files = dt.files ? [...dt.files] : [];
  if (entries.length && entries.every(Boolean)) {
    setTransfersBusyHint(true);
    const res = await walkEntries(entries.map((entry) => ({ entry, prefix: '' })));
    setTransfersBusyHint(false);
    if (res.errors.length) toast(`Some items could not be read: ${res.errors[0]}`, 'error');
    const ignored = ignoredGroup(res.ignored.map((r) => r.entry.name), destDir, async () => {
      const again = await walkEntries(res.ignored, { prune: false });
      return { list: again.files, emptyDirs: again.emptyDirs, errors: again.errors };
    });
    await enqueueUploads(res.files, res.emptyDirs, destDir, ignored);
  } else {
    await enqueueUploads(files.map((f) => ({ file: f, rel: f.name })), [], destDir);
  }
}

function setTransfersBusyHint(on) {
  document.body.style.setProperty('cursor', on ? 'progress' : '');
}

// ============================================================ upload queue

/**
 * Item status: queued → (conflict) → uploading → done | skipped | failed | cancelled.
 * Each item runs in its own try/finally so one failure never stalls the queue.
 */
const queue = [];
let scanFrom = 0; // index before which no item is 'queued'
let active = 0;
let nextId = 1;
let session = null;
let promptChain = Promise.resolve();

function newSession() {
  return {
    started: performance.now(),
    sampleBytes: 0,
    sampleTime: performance.now(),
    speed: 0,
    sentBytes: 0, // monotonic counter of bytes reported by progress events
    doneTimes: [], // completion timestamps (for the files/s rate)
    ignored: [], // ignoredGroup()s of the batches in this session
    timer: null,
  };
}

function isFinished(item) {
  return item.status === 'done' || item.status === 'skipped' || item.status === 'failed' || item.status === 'cancelled';
}

function isActiveQueue() {
  return queue.some((i) => !isFinished(i));
}

/** Make sure a session exists; true when this call started it. */
function ensureSession() {
  if (session) return false;
  // Starting fresh: drop finished items from the previous run.
  for (let i = queue.length - 1; i >= 0; i--) {
    if (isFinished(queue[i])) {
      queue[i].li?.remove();
      queue.splice(i, 1);
    }
  }
  scanFrom = 0;
  session = newSession();
  session.timer = setInterval(sampleSpeed, SPEED_SAMPLE_MS);
  $('transfers').hidden = false;
  return true;
}

/** The error for a file over the server's `--max-upload` limit, else ''. */
function tooLargeMessage(size) {
  const max = state.info.maxUpload;
  if (max === null || max === undefined || size <= max) return '';
  return `Larger than the server's upload limit (${formatSize(max)})`;
}

/** `ignored`: the ignoredGroup() this batch left out, reported with its summary. */
async function enqueueUploads(list, emptyDirs, destDir, ignored = null) {
  if (state.info.readOnly) {
    toast(state.info.locked ? 'Unlock to make changes.' : 'The server is in read-only mode.', 'error');
    return;
  }
  if (list.length === 0 && emptyDirs.length === 0) {
    if (ignored) showIgnored(ignored);
    return;
  }

  // Create empty folders (the browser only exposes them for drag-and-drop).
  for (const d of emptyDirs) {
    try {
      await api('POST', '/api/mkdir', { json: { path: joinPath(destDir, d), existOk: true } });
    } catch (e) {
      toast(`Could not create folder “${d}”: ${errorMessage(e)}`, 'error');
    }
  }
  if (list.length === 0) {
    toast(`Created ${emptyDirs.length} folder${emptyDirs.length === 1 ? '' : 's'}`, 'success');
    if (destDir === state.path) scheduleRefresh();
    if (ignored) showIgnored(ignored);
    return;
  }

  const batch = { applyAll: null, conflicts: 0 };
  const items = list.map(({ file, rel }) => ({
    id: nextId++,
    file,
    name: baseName(rel),
    target: joinPath(destDir, rel),
    size: file.size,
    loaded: 0,
    status: 'queued',
    exists: false,
    existsKind: null, // 'file' | 'dir' when `exists`
    error: '',
    xhr: null,
    batch,
    li: null,
  }));

  // Files over the server's limit fail now, without sending a byte.
  for (const it of items) {
    const msg = tooLargeMessage(it.size);
    if (msg) {
      it.status = 'failed';
      it.error = msg;
    }
  }

  // Pre-check which targets already exist so we can ask before sending data.
  try {
    const checkable = items.filter((it) => it.status === 'queued');
    for (let i = 0; i < checkable.length; i += 5000) {
      const chunk = checkable.slice(i, i + 5000);
      const res = await api('POST', '/api/exists', { json: { paths: chunk.map((it) => it.target) } });
      res.exists.forEach((ex, j) => {
        chunk[j].exists = ex;
        chunk[j].existsKind = (res.kinds && res.kinds[j]) || null;
      });
    }
  } catch {
    // Not fatal: the server will answer 409 for conflicts anyway.
  }
  batch.conflicts = items.filter((it) => it.exists).length;

  // Start (or join) the session only now, with no await before the push: the
  // previous batch can finish during the pre-check above and clear `session`.
  const started = ensureSession();
  if (ignored) session.ignored.push(ignored);
  for (const it of items) queue.push(it);
  if (started) announce(`Uploading ${items.length} file${items.length === 1 ? '' : 's'}`);
  renderTransfers();
  pump();
  // A batch that failed entirely at enqueue never starts an item, so nothing
  // else would end the session.
  maybeFinishSession();
}

function pump() {
  while (active < UPLOAD_CONCURRENCY) {
    while (scanFrom < queue.length && queue[scanFrom].status !== 'queued') scanFrom++;
    const item = queue[scanFrom];
    if (!item) break;
    active++;
    item.status = 'starting';
    runItem(item).finally(() => {
      active--;
      if (session && (item.status === 'done' || item.status === 'skipped')) session.doneTimes.push(performance.now());
      scheduleTransferRender();
      pump();
      maybeFinishSession();
    });
  }
}

function askConflict(item) {
  const batch = item.batch;
  const run = async () => {
    const isDir = item.existsKind === 'dir';
    // A folder can never be overwritten by a file, so "overwrite for all"
    // doesn't apply to folder clashes: those still ask.
    if (batch.applyAll && !(isDir && batch.applyAll === 'overwrite')) return batch.applyAll;
    if (item.cancelled) return 'skip';
    const where = parentPath(item.target) ? `“${parentPath(item.target)}”` : 'the shared folder';
    $('conflict-title').textContent = isDir ? 'Folder already exists' : 'File already exists';
    const name = el('strong', { text: `“${item.name}”` });
    $('conflict-text').replaceChildren(...(isDir
      ? [
        document.createTextNode('A folder named '),
        name,
        document.createTextNode(` exists in ${where}. A file can’t replace a folder, but you can keep both.`),
      ]
      : [name, document.createTextNode(` already exists in ${where}.`)]));
    $('conflict-dialog').querySelector('[data-choice="overwrite"]').disabled = isDir;
    const remaining = queue.filter((i) => i.batch === batch && i.exists && !isFinished(i) && i !== item).length;
    $('conflict-all').checked = false;
    $('conflict-all-label').textContent = remaining > 0
      ? `Apply to all remaining conflicts in this upload (${remaining} more)`
      : 'Apply to all remaining conflicts in this upload';
    const choice = await openDialog($('conflict-dialog'), null, { cancelValue: 'skip' });
    if ($('conflict-all').checked) batch.applyAll = choice;
    return choice;
  };
  const p = promptChain.then(run, run);
  promptChain = p.catch(() => {});
  return p;
}

function xhrUpload(item, mode) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    item.xhr = xhr;
    const params = { path: item.target, conflict: mode };
    if (item.file.lastModified) params.mtime = item.file.lastModified;
    xhr.open('PUT', apiUrl('/api/upload', params));
    xhr.setRequestHeader('X-LanShare', '1');
    for (const [k, v] of Object.entries(withPassphrase())) xhr.setRequestHeader(k, v);
    xhr.upload.onprogress = (e) => {
      const delta = e.loaded - item.loaded;
      if (delta > 0 && session) session.sentBytes += delta;
      item.loaded = e.loaded;
      scheduleTransferRender();
    };
    xhr.onload = () => {
      let body = null;
      try { body = JSON.parse(xhr.responseText); } catch { /* ignore */ }
      resolve({ status: xhr.status, body });
    };
    xhr.onerror = () => reject(new Error('Network error (connection lost)'));
    xhr.ontimeout = () => reject(new Error('Timed out'));
    xhr.onabort = () => reject(new CancelError());
    xhr.send(item.file);
  });
}

async function runItem(item) {
  try {
    // Also guards Retry: the limit applies however the item got here.
    const tooLarge = tooLargeMessage(item.size);
    if (tooLarge) throw new Error(tooLarge);
    let mode = 'ask';
    if (item.exists) {
      item.status = 'conflict';
      scheduleTransferRender();
      mode = await askConflict(item);
      if (item.cancelled) throw new CancelError();
      if (mode === 'skip') {
        item.status = 'skipped';
        return;
      }
    }
    for (let attempt = 0; attempt < 3; attempt++) {
      if (item.cancelled) throw new CancelError();
      item.status = 'uploading';
      item.loaded = 0;
      scheduleTransferRender();
      const res = await xhrUpload(item, mode);
      if (res.status >= 200 && res.status < 300) {
        if (res.body && res.body.skipped) {
          item.status = 'skipped';
        } else {
          item.status = 'done';
          item.loaded = item.size;
          if (res.body && res.body.name && res.body.name !== item.name) item.finalName = res.body.name;
        }
        return;
      }
      if (res.status === 409 && mode === 'ask') {
        // Appeared since the pre-check (or the pre-check failed): ask now.
        item.status = 'conflict';
        scheduleTransferRender();
        try {
          const r = await api('POST', '/api/exists', { json: { paths: [item.target] } });
          item.existsKind = (r.kinds && r.kinds[0]) || null;
        } catch { /* the dialog just offers all choices */ }
        mode = await askConflict(item);
        if (item.cancelled) throw new CancelError();
        if (mode === 'skip') {
          item.status = 'skipped';
          return;
        }
        continue;
      }
      if (res.status === 401) onUnauthorized();
      throw new ApiError(res.status, (res.body && res.body.error) || `Upload failed (HTTP ${res.status})`);
    }
    throw new Error('Upload failed after repeated conflicts');
  } catch (e) {
    if (e instanceof CancelError || item.cancelled) {
      item.status = 'cancelled';
    } else {
      item.status = 'failed';
      item.error = errorMessage(e);
    }
  } finally {
    item.xhr = null;
  }
}

function cancelItem(item) {
  if (isFinished(item)) return;
  item.cancelled = true;
  if (item.xhr) item.xhr.abort();
  else if (item.status === 'queued') item.status = 'cancelled';
  scheduleTransferRender();
  maybeFinishSession();
}

function cancelAll() {
  for (const item of queue) cancelItem(item);
}

/** Re-queue failed/cancelled items. All are marked queued *before* a new
 *  session starts, because starting a session prunes finished items. */
function retryItems(items) {
  const list = items.filter((i) => i.status === 'failed' || i.status === 'cancelled');
  if (list.length === 0) return;
  for (const item of list) {
    item.status = 'queued';
    item.cancelled = false;
    item.error = '';
    item.loaded = 0;
    // The server decides again; ask on conflict unless the batch already chose.
    item.exists = false;
    item.existsKind = null;
  }
  ensureSession();
  scanFrom = 0;
  renderTransfers();
  pump();
}

function retryItem(item) {
  retryItems([item]);
}

function maybeFinishSession() {
  if (!session || active > 0 || isActiveQueue()) return;
  clearInterval(session.timer);
  const count = (s) => queue.filter((i) => i.status === s).length;
  const done = count('done');
  const skipped = count('skipped');
  const failed = count('failed');
  const cancelled = count('cancelled');
  const parts = [`${done} uploaded`];
  if (skipped) parts.push(`${skipped} skipped`); // conflicts the user chose to skip
  if (failed) parts.push(`${failed} failed`);
  if (cancelled) parts.push(`${cancelled} cancelled`);
  const ignored = session.ignored.filter((g) => !g.used); // skipped by name, never queued
  if (ignored.length) parts.push(ignoredText(ignored));
  const elapsed = (performance.now() - session.started) / 1000;
  session = null;
  const summary = parts.join(', ');
  const message = elapsed > 1 && done ? `${summary} in ${formatDuration(elapsed)}` : summary;
  const type = failed ? 'error' : done ? 'success' : 'info';
  if (ignored.length) {
    // The button makes this toast interactive, so it can't be aria-hidden: its
    // status role announces it instead of announce().
    toast(message, type, undefined, { action: ignoredAction(ignored) });
  } else {
    announce(message);
    toast(message, type, undefined, { silent: true });
  }
  renderTransfers();
  scheduleRefresh();
  loadInfo();
}

function sampleSpeed() {
  if (!session) return;
  const now = performance.now();
  const dt = (now - session.sampleTime) / 1000;
  if (dt <= 0) return;
  const inst = (session.sentBytes - session.sampleBytes) / dt;
  session.speed = session.speed ? session.speed * (1 - SPEED_ALPHA) + inst * SPEED_ALPHA : inst;
  if (session.speed < 1) session.speed = 0;
  session.sampleBytes = session.sentBytes;
  session.sampleTime = now;
  const cutoff = now - FILE_RATE_WINDOW_MS;
  let k = 0;
  while (k < session.doneTimes.length && session.doneTimes[k] < cutoff) k++;
  if (k) session.doneTimes.splice(0, k);
  scheduleTransferRender();
}

// ------------------------------------------------------------ transfer panel
//
// Only a bounded window of items is kept in the DOM (active, failed/cancelled,
// the next few queued and the most recent completed ones) and the panel is
// redrawn at most every TRANSFER_RENDER_MS, so a 10,000-file upload doesn't
// starve the main thread (which would delay XHR callbacks and slow uploads).

const TRANSFER_RENDER_MS = 200;
const LIST_MAX_QUEUED = 25;
const LIST_MAX_DONE = 15;
const LIST_MAX_PROBLEMS = 200;
const FILE_RATE_WINDOW_MS = 15000;

const STATUS_LABEL = {
  queued: 'Queued',
  starting: 'Starting…',
  conflict: 'Waiting for your choice…',
  uploading: '',
  done: 'Done',
  skipped: 'Skipped',
  failed: 'Failed',
  cancelled: 'Cancelled',
};

function setText(node, text) {
  if (node._text !== text) {
    node.textContent = text;
    node._text = text;
  }
}

function setHidden(node, hidden) {
  if (node.hidden !== hidden) node.hidden = hidden;
}

function setWidth(node, pct) {
  const w = `${Math.round(pct * 2) / 2}%`;
  if (node._w !== w) {
    node.style.setProperty('width', w);
    node._w = w;
  }
}

function buildTransferItem(item) {
  const li = el('li', { class: 'tr-item' });
  const name = el('span', { class: 'tr-name', text: item.target, title: item.target });
  const status = el('span', { class: 'tr-status' });
  const retry = el('button', { type: 'button', class: 'icon-btn', title: 'Retry', 'aria-label': `Retry ${item.name}`, onclick: () => retryItem(item) }, icon('retry'));
  const cancel = el('button', { type: 'button', class: 'icon-btn', title: 'Cancel', 'aria-label': `Cancel ${item.name}`, onclick: () => cancelItem(item) }, icon('x'));
  const fill = el('div', { class: 'bar-fill' });
  const bar = el('div', { class: 'bar' }, fill);
  const err = el('div', { class: 'tr-error' });
  li.append(el('div', { class: 'tr-row' }, name, status, retry, cancel), bar, err);
  li._parts = { status, retry, cancel, fill, bar, err };
  return li;
}

function updateTransferItem(item) {
  const li = item.li;
  if (!li) return;
  const p = li._parts;
  const cls = `tr-item ${item.status}`;
  if (li._cls !== cls) {
    li.className = cls;
    li._cls = cls;
  }
  const pct = item.size ? Math.min(100, (item.loaded / item.size) * 100) : 0;
  let text;
  if (item.status === 'uploading') text = `${formatSize(item.loaded)} / ${formatSize(item.size)} · ${Math.floor(pct)}%`;
  else if (item.status === 'done' && item.finalName) text = `Done (saved as “${item.finalName}”)`;
  else text = STATUS_LABEL[item.status] || item.status;
  setText(p.status, text);
  setWidth(p.fill, item.status === 'done' ? 100 : pct);
  setHidden(p.bar, !(item.status === 'uploading' || (item.status === 'failed' && item.loaded > 0)));
  if (p.fill._failed !== (item.status === 'failed')) {
    p.fill._failed = item.status === 'failed';
    p.fill.classList.toggle('failed', p.fill._failed);
  }
  setHidden(p.err, item.status !== 'failed');
  setText(p.err, item.status === 'failed' ? item.error : '');
  setHidden(p.retry, !(item.status === 'failed' || item.status === 'cancelled'));
  setHidden(p.cancel, isFinished(item));
}

let transferTimer = 0;
let lastTransferRender = 0;
function scheduleTransferRender() {
  if (transferTimer) return;
  const wait = Math.max(0, lastTransferRender + TRANSFER_RENDER_MS - performance.now());
  transferTimer = setTimeout(() => {
    transferTimer = 0;
    renderTransfers();
  }, wait);
}

const moreLi = el('li', { class: 'tr-item tr-more' });

function renderTransfers() {
  lastTransferRender = performance.now();
  if (transferTimer) {
    clearTimeout(transferTimer);
    transferTimer = 0;
  }
  const list = $('tr-list');
  if (queue.length === 0) {
    $('transfers').hidden = true;
    list.replaceChildren();
    return;
  }
  $('transfers').hidden = false;

  let total = 0;
  let sent = 0;
  // Progress rule: a failed file counts as done for the bar (so the percentage
  // never drops or leaps when one fails) but not for the byte counter, which
  // only counts bytes that were really sent. Cancelled files count for neither.
  let failedBytes = 0;
  let doneFiles = 0;
  let counted = 0;
  let failed = 0;
  let remainingFiles = 0;
  const activeItems = [];
  const problems = [];
  const queued = [];
  const done = [];
  let hiddenQueued = 0;
  let hiddenProblems = 0;
  for (const i of queue) {
    switch (i.status) {
      case 'failed':
        failed++;
        failedBytes += i.size;
        // fallthrough
      case 'cancelled':
        if (problems.length < LIST_MAX_PROBLEMS) problems.push(i);
        else hiddenProblems++;
        continue;
      case 'skipped':
        doneFiles++;
        counted++;
        done.push(i);
        continue;
      case 'done':
        doneFiles++;
        counted++;
        total += i.size;
        sent += i.size;
        done.push(i);
        continue;
      case 'queued':
        if (queued.length < LIST_MAX_QUEUED) queued.push(i);
        else hiddenQueued++;
        break;
      default:
        activeItems.push(i);
    }
    counted++;
    remainingFiles++;
    total += i.size;
    sent += Math.min(i.loaded, i.size);
  }

  // List window.
  const recentDone = done.slice(-LIST_MAX_DONE).reverse();
  for (let k = 0; k < done.length - LIST_MAX_DONE; k++) done[k].li = null; // free DOM of old items
  const shown = [...activeItems, ...problems, ...queued, ...recentDone];
  const nodes = shown.map((it) => {
    if (!it.li) it.li = buildTransferItem(it);
    updateTransferItem(it);
    return it.li;
  });
  const more = [];
  if (hiddenQueued) more.push(`${hiddenQueued.toLocaleString()} more queued`);
  if (hiddenProblems) more.push(`${hiddenProblems.toLocaleString()} more failed/cancelled`);
  const hiddenDone = done.length - recentDone.length;
  if (hiddenDone) more.push(`${hiddenDone.toLocaleString()} more completed`);
  if (more.length) {
    setText(moreLi, `+ ${more.join(' · ')}`);
    nodes.splice(activeItems.length + problems.length + queued.length, 0, moreLi);
  }
  const children = list.children;
  const same = nodes.length === children.length && nodes.every((n, idx) => children[idx] === n);
  if (!same) list.replaceChildren(...nodes);

  // Overall progress.
  const busy = remainingFiles > 0;
  const barTotal = total + failedBytes;
  const pct = barTotal ? ((sent + failedBytes) / barTotal) * 100 : (busy ? 0 : 100);
  const fill = $('tr-bar');
  setWidth(fill, pct);
  fill.classList.toggle('done', !busy && failed === 0);
  fill.classList.toggle('failed', !busy && failed > 0);

  setText($('tr-title'), busy
    ? `Uploading ${doneFiles.toLocaleString()} of ${counted.toLocaleString()} file${counted === 1 ? '' : 's'}`
    : `Uploads finished${failed ? ` — ${failed} failed` : ''}`);
  let stats;
  if (!busy && failed > 0) {
    // Finished with failures: a percentage would read as success, so give the
    // file counts (and the bytes that did go through, if any).
    const files = doneFiles + failed;
    stats = [`${doneFiles.toLocaleString()} of ${files.toLocaleString()} file${files === 1 ? '' : 's'}`, `${failed.toLocaleString()} failed`];
    if (sent > 0) stats.push(`${formatSize(sent)} uploaded`);
  } else {
    stats = [`${formatSize(sent)} of ${formatSize(total)}`, `${Math.floor(pct)}%`];
    if (failed > 0) stats.push(`${failed.toLocaleString()} failed`);
  }
  if (busy && session) {
    const now = performance.now();
    const windowSec = Math.min(FILE_RATE_WINDOW_MS, now - session.started) / 1000;
    const fileRate = session.doneTimes.length >= 5 && windowSec > 0.5 ? session.doneTimes.length / windowSec : 0;
    const sp = session.speed >= 1 ? session.speed : 0;
    if (sp > 0) stats.push(formatSpeed(sp));
    if (fileRate >= 2) stats.push(`${Math.round(fileRate)} files/s`);
    // Bytes-limited vs. per-file-overhead-limited estimate: take the larger.
    let eta = sp > 0 ? (total - sent) / sp : NaN;
    if (fileRate > 0) {
      const byFiles = remainingFiles / fileRate;
      eta = isFinite(eta) ? Math.max(eta, byFiles) : byFiles;
    }
    const stalled = sp === 0 && fileRate === 0 && now - session.started > 5000;
    if (stalled) stats.push('stalled — waiting for the server…');
    else if (isFinite(eta) && eta < 30 * 86400 && sent > 0) stats.push(`${formatDuration(eta)} left`);
  }
  setText($('tr-stats'), stats.join(' · '));
  setHidden($('tr-cancel-all'), !busy);
  setHidden($('tr-clear'), busy);
  setHidden($('tr-retry-all'), failed === 0);
}

function clearTransfers() {
  if (isActiveQueue()) return;
  for (const i of queue) i.li = null;
  queue.length = 0;
  scanFrom = 0;
  renderTransfers();
}

// ============================================================ live updates

// Browsers allow ~6 HTTP/1.1 connections per host across all tabs, and every
// tab keeps one EventSource open. A hidden tab therefore lets go of it after a
// short grace period and picks it up again (with a refresh) when shown.
const LIVE_HIDDEN_GRACE_MS = 5000;

let eventSource = null;
let eventPath = null;
let reconnectTimer = null;
let hideTimer = null;
let eventsPaused = false;

function setLive(on, offTitle = 'Live updates: reconnecting…') {
  const l = $('live');
  l.classList.toggle('on', on);
  l.classList.toggle('off', !on);
  l.title = on ? 'Live updates: connected' : offTitle;
}

function armHideTimer() {
  if (hideTimer || eventsPaused) return;
  hideTimer = setTimeout(() => {
    hideTimer = null;
    if (document.visibilityState === 'hidden') pauseEvents();
  }, LIVE_HIDDEN_GRACE_MS);
}

function pauseEvents() {
  eventsPaused = true;
  clearTimeout(reconnectTimer);
  if (eventSource) eventSource.close();
  eventSource = null;
  setLive(false, 'Live updates: paused while this tab is hidden');
}

function resumeEvents() {
  clearTimeout(hideTimer);
  hideTimer = null;
  if (!eventsPaused) return;
  eventsPaused = false;
  setLive(false);
  connectEvents(state.path);
}

function connectEvents(path) {
  if (eventsPaused) {
    eventPath = path;
    return;
  }
  if (document.visibilityState === 'hidden') armHideTimer();
  if (eventSource && eventPath === path) return;
  if (eventSource) eventSource.close();
  clearTimeout(reconnectTimer);
  eventPath = path;
  const es = new EventSource(apiUrl('/api/events', { path }));
  eventSource = es;
  es.addEventListener('ready', () => setLive(true));
  es.addEventListener('change', () => scheduleRefresh());
  es.addEventListener('gone', () => leaveMissingFolder(state.path));
  es.addEventListener('error', () => {
    setLive(false);
    if (es.readyState === EventSource.CLOSED) {
      // The server refused (e.g. folder gone) — retry later, and refresh.
      reconnectTimer = setTimeout(() => {
        if (eventSource === es && !eventsPaused) {
          eventSource = null;
          connectEvents(state.path);
          scheduleRefresh();
        }
      }, 5000);
    }
  });
  let opened = false;
  es.addEventListener('open', () => {
    // After a reconnect we may have missed events.
    if (opened && state.loaded) scheduleRefresh();
    opened = true;
  });
}

// ============================================================ info

/** Returns false when the server couldn't be reached. */
async function loadInfo() {
  try {
    const info = await api('GET', '/api/info');
    const wasRo = state.info.readOnly;
    // Without the passphrase the page is the read-only page, plus an Unlock button.
    info.locked = !!(info.passphrase && !info.unlocked);
    if (info.locked) info.readOnly = true;
    state.info = info;
    document.body.classList.toggle('read-only', !!info.readOnly);
    const note = info.locked ? 'locked' : (info.readOnly ? 'read-only' : '');
    $('footer-space').textContent = info.freeBytes != null
      ? `${formatSize(info.freeBytes)} free${info.totalBytes ? ` of ${formatSize(info.totalBytes)}` : ''}${note ? ` · ${note}` : ''}`
      : note;
    $('footer-version').textContent = `LanShare v${info.version}`;
    $('btn-unlock').hidden = !info.locked;
    if (wasRo !== !!info.readOnly && state.loaded) render();
    else renderToolbar();
    return true;
  } catch {
    return false; // footer only
  }
}

async function unlock() {
  const dlg = $('unlock-dialog');
  const input = $('unlock-input');
  const onKey = (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      $('unlock-ok').click();
    }
  };
  input.addEventListener('keydown', onKey);
  let message = '';
  for (;;) {
    input.value = '';
    $('unlock-error').textContent = message;
    const choice = await openDialog(dlg, null, { focus: input });
    if (choice !== 'ok') break;
    storePassphrase(input.value);
    const reached = await loadInfo();
    if (reached && !state.info.locked) {
      toast('Unlocked. You can make changes now.');
      break;
    }
    storePassphrase('');
    message = reached ? 'Wrong passphrase.' : 'Could not reach the server.';
  }
  input.removeEventListener('keydown', onKey);
  input.value = '';
}

// ============================================================ drag & drop

let dragDepth = 0;

function dragHasFiles(e) {
  return e.dataTransfer && [...e.dataTransfer.types].includes('Files');
}

function dropTargetDir(e) {
  const tr = e.target instanceof Element ? e.target.closest('#rows tr') : null;
  if (tr && tr.dataset.kind === 'dir') return { dir: joinPath(state.path, tr.dataset.name), tr };
  return { dir: state.path, tr: null };
}

let dropHighlight = null;
function setDropHighlight(tr) {
  if (dropHighlight === tr) return;
  dropHighlight?.classList.remove('drop-into');
  dropHighlight = tr;
  tr?.classList.add('drop-into');
}

function hideOverlay() {
  dragDepth = 0;
  $('drop-overlay').hidden = true;
  setDropHighlight(null);
}

function setupDragDrop() {
  window.addEventListener('dragenter', (e) => {
    if (!dragHasFiles(e) || state.info.readOnly) return;
    e.preventDefault();
    dragDepth++;
    $('drop-overlay').hidden = false;
  });
  window.addEventListener('dragover', (e) => {
    if (!dragHasFiles(e)) return;
    e.preventDefault();
    if (state.info.readOnly) {
      e.dataTransfer.dropEffect = 'none';
      return;
    }
    e.dataTransfer.dropEffect = 'copy';
    const { dir, tr } = dropTargetDir(e);
    setDropHighlight(tr);
    $('drop-target').textContent = dir ? `“${dir}”` : 'the shared folder';
  });
  window.addEventListener('dragleave', (e) => {
    if (!dragHasFiles(e)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) hideOverlay();
  });
  window.addEventListener('drop', (e) => {
    if (!dragHasFiles(e)) return;
    e.preventDefault();
    const { dir } = dropTargetDir(e);
    hideOverlay();
    if (state.info.readOnly) return;
    handleDrop(e.dataTransfer, dir).catch((err) => toast(`Upload failed: ${errorMessage(err)}`, 'error'));
  });
  window.addEventListener('blur', hideOverlay);
}

// ============================================================ text editor

// A plain <textarea> editor for UTF-8 text files. Saving is an upload with
// `conflict=overwrite` plus `ifModified`/`ifSize`, so the server refuses (412)
// if the file changed since it was read; a new file is created with
// `conflict=ask`, so an existing one is never replaced.

const IS_MAC = /Mac|iPhone|iPad/.test(navigator.userAgent);
const BOM = [0xef, 0xbb, 0xbf];
const saveTimeFmt = new Intl.DateTimeFormat(undefined, { timeStyle: 'short' });

// ---- line diff and three-way merge (pure, no DOM) ----

/** Text → lines, each keeping its own "\n", so a missing final newline is part
 *  of the last line and a change to it is a change to that line. */
function splitLines(text) {
  return text.match(/[^\n]*\n|[^\n]+$/g) || [];
}

/** Past this many edits the Myers search gives up and reports one big change. */
const DIFF_MAX_EDITS = 1000;

/** `a` → `b` as hunks `{ as, ae, bs, be }`: lines `a[as..ae)` became `b[bs..be)`. */
function diffHunks(a, b) {
  let lo = 0;
  while (lo < a.length && lo < b.length && a[lo] === b[lo]) lo++;
  let ae = a.length;
  let be = b.length;
  while (ae > lo && be > lo && a[ae - 1] === b[be - 1]) {
    ae--;
    be--;
  }
  if (lo === ae && lo === be) return [];
  const whole = [{ as: lo, ae, bs: lo, be }];
  if (lo === ae || lo === be) return whole;
  // Compare small integers, not strings.
  const ids = new Map();
  const id = (line) => {
    let n = ids.get(line);
    if (n === undefined) ids.set(line, (n = ids.size));
    return n;
  };
  const x = a.slice(lo, ae).map(id);
  const y = b.slice(lo, be).map(id);
  const n = x.length;
  const m = y.length;
  const limit = Math.min(n + m, DIFF_MAX_EDITS);
  const off = limit + 1;
  let v = new Int32Array(2 * limit + 3);
  const trace = [];
  let found = -1;
  for (let d = 0; d <= limit && found < 0; d++) {
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      let px = k === -d || (k !== d && v[off + k - 1] < v[off + k + 1]) ? v[off + k + 1] : v[off + k - 1] + 1;
      let py = px - k;
      while (px < n && py < m && x[px] === y[py]) {
        px++;
        py++;
      }
      v[off + k] = px;
      if (px >= n && py >= m) {
        found = d;
        break;
      }
    }
  }
  if (found < 0) return whole;
  const removed = new Uint8Array(n);
  const added = new Uint8Array(m);
  let px = n;
  let py = m;
  for (let d = found; d > 0; d--) {
    const prev = trace[d];
    const k = px - py;
    const down = k === -d || (k !== d && prev[off + k - 1] < prev[off + k + 1]);
    const prevK = down ? k + 1 : k - 1;
    const prevX = prev[off + prevK];
    const prevY = prevX - prevK;
    if (down) added[prevY] = 1;
    else removed[prevX] = 1;
    px = prevX;
    py = prevY;
  }
  const hunks = [];
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if ((i < n && removed[i]) || (j < m && added[j])) {
      const hs = i;
      const bs = j;
      while (i < n && removed[i]) i++;
      while (j < m && added[j]) j++;
      hunks.push({ as: lo + hs, ae: lo + i, bs: lo + bs, be: lo + j });
    } else {
      i++;
      j++;
    }
  }
  return hunks;
}

const sameLines = (p, q) => p.length === q.length && p.every((l, i) => l === q[i]);

/** Three-way merge of line arrays. Returns the chunks in order:
 *  `{ kind: 'same', lines }`, or a change with the `base` lines it replaces:
 *  `yours` / `theirs` (one side changed them), `both` (the same change on both
 *  sides, in `lines`) or `conflict` (different changes, in `ours` and `theirs`).
 *  Changes that merely sit next to each other don't conflict. */
function merge3(base, ours, theirs) {
  const ho = diffHunks(base, ours);
  const ht = diffHunks(base, theirs);
  const overlaps = (cs, ce, h) => (h.as < ce && cs < h.ae) || (h.as === h.ae && cs === ce && h.as === cs);
  const chunks = [];
  let pos = 0;
  let i = 0;
  let j = 0;
  let dO = 0; // ours index − base index at `pos`
  let dT = 0;
  while (i < ho.length || j < ht.length) {
    const a = ho[i];
    const b = ht[j];
    const fromOurs = !b || (a && (a.as < b.as || (a.as === b.as && a.ae <= b.ae)));
    const first = fromOurs ? ho[i++] : ht[j++];
    const co = fromOurs ? [first] : [];
    const ct = fromOurs ? [] : [first];
    const cs = first.as;
    let ce = first.ae;
    for (let moved = true; moved;) {
      moved = false;
      if (i < ho.length && overlaps(cs, ce, ho[i])) {
        ce = Math.max(ce, ho[i].ae);
        co.push(ho[i++]);
        moved = true;
      }
      if (j < ht.length && overlaps(cs, ce, ht[j])) {
        ce = Math.max(ce, ht[j].ae);
        ct.push(ht[j++]);
        moved = true;
      }
    }
    if (cs > pos) chunks.push({ kind: 'same', lines: base.slice(pos, cs) });
    const grow = (hs) => hs.reduce((n, h) => n + (h.be - h.bs) - (h.ae - h.as), 0);
    const nO = dO + grow(co);
    const nT = dT + grow(ct);
    const oursL = ours.slice(cs + dO, ce + nO);
    const theirsL = theirs.slice(cs + dT, ce + nT);
    const baseL = base.slice(cs, ce);
    if (!ct.length) chunks.push({ kind: 'yours', base: baseL, lines: oursL });
    else if (!co.length) chunks.push({ kind: 'theirs', base: baseL, lines: theirsL });
    else if (sameLines(oursL, theirsL)) chunks.push({ kind: 'both', base: baseL, lines: oursL });
    else chunks.push({ kind: 'conflict', base: baseL, ours: oursL, theirs: theirsL });
    pos = ce;
    dO = nO;
    dT = nT;
  }
  if (pos < base.length) chunks.push({ kind: 'same', lines: base.slice(pos) });
  return chunks;
}

const CONFLICT_YOURS = '<<<<<<< yours';
const CONFLICT_THEIRS = '>>>>>>> theirs';

/** The merged text; a conflict becomes a git-style block. */
function mergedText(chunks) {
  const endNl = (lines) => (lines.length && !lines[lines.length - 1].endsWith('\n')
    ? [...lines.slice(0, -1), `${lines[lines.length - 1]}\n`]
    : lines);
  const out = [];
  for (const c of chunks) {
    if (c.kind === 'conflict') {
      out.push(`${CONFLICT_YOURS}\n`, ...endNl(c.ours), '=======\n', ...endNl(c.theirs), `${CONFLICT_THEIRS}\n`);
    } else {
      out.push(...c.lines);
    }
  }
  return out.join('');
}

const hasConflictMarkers = (text) => new RegExp(`^${CONFLICT_YOURS}$`, 'm').test(text)
  && new RegExp(`^${CONFLICT_THEIRS}$`, 'm').test(text);

const editor = {
  open: false,
  /** Bumped on every open and close, so a late response can tell it's stale. */
  session: 0,
  dir: '',
  name: '',
  path: '',
  /** Not on disk yet: the first save creates it. */
  creating: false,
  /** `{ modified, size }` of the version the buffer is based on. */
  version: null,
  bom: false,
  eol: '\n',
  /** The file's bytes as last loaded or saved (a save without edits resends them). */
  original: null,
  /** The textarea's value at that point (browsers normalise line breaks to \n). */
  loadedValue: '',
  /** The buffer came from a merge that may still hold conflict markers. */
  merged: false,
  saving: false,
  returnFocus: null,
};

function editorDirty() {
  return editor.open && $('editor-text').value !== editor.loadedValue;
}

/** UTF-8 bytes → `{ text, bom, eol }`, or null if they aren't UTF-8 text. */
function decodeText(bytes) {
  const bom = bytes.length >= 3 && BOM.every((b, i) => bytes[i] === b);
  let text;
  try {
    text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bom ? bytes.subarray(3) : bytes);
  } catch {
    return null;
  }
  if (text.includes('\0')) return null;
  // CRLF only when every line break is one; mixed files are saved with \n.
  const crlf = text.includes('\r\n') && !/(^|[^\r])\n/.test(text);
  return { text, bom, eol: crlf ? '\r\n' : '\n' };
}

/** The textarea value → bytes, restoring the file's line breaks and BOM. */
function encodeText(value) {
  const bytes = new TextEncoder().encode(editor.eol === '\r\n' ? value.replace(/\n/g, '\r\n') : value);
  if (!editor.bom) return bytes;
  const out = new Uint8Array(bytes.length + 3);
  out.set(BOM);
  out.set(bytes, 3);
  return out;
}

function setEditorStatus(text, kind = '') {
  const s = $('editor-status');
  s.textContent = text;
  s.className = `editor-status ${kind}`.trim();
}

/** Fetch `dir/name` for editing: `{ text, bom, eol, original, version }`.
 *  Throws an Error with a message for the user. */
async function loadForEdit(dir, name) {
  // The version comes from a listing taken *before* the content, so it can
  // only be older than what we read: the worst case is a needless conflict
  // prompt on save, never a silently lost update.
  const data = await api('GET', '/api/list', { params: { path: dir } });
  const entry = data.entries.find((e) => e.name === name);
  if (!entry || entry.kind !== 'file') throw new Error(`“${name}” no longer exists.`);
  const tooLarge = new Error(`“${name}” is too large to edit in the browser (over ${formatSize(EDIT_MAX_BYTES)}); download it instead.`);
  if (entry.size > EDIT_MAX_BYTES) throw tooLarge;
  let res;
  try {
    res = await fetch(downloadUrl(joinPath(dir, name)), { cache: 'no-store' });
  } catch {
    throw new Error('Network error — is the LanShare server still running?');
  }
  if (!res.ok) throw new Error(await readError(res));
  const original = new Uint8Array(await res.arrayBuffer());
  if (original.length > EDIT_MAX_BYTES) throw tooLarge;
  const decoded = decodeText(original);
  if (!decoded) throw new Error(`“${name}” is not a UTF-8 text file, so it can’t be edited in the browser.`);
  return { ...decoded, original, version: { modified: entry.modified, size: entry.size } };
}

/** Put a loaded file (or an empty new one) into the editor. */
function fillEditor(o) {
  Object.assign(editor, {
    version: o.version, original: o.original, bom: o.bom, eol: o.eol, creating: !!o.creating, merged: false,
  });
  const ta = $('editor-text');
  ta.value = o.text;
  editor.loadedValue = ta.value;
  ta.setSelectionRange(0, 0);
  ta.scrollTop = 0;
  ta.scrollLeft = 0;
  highlight.setLang(langOf(extOf(editor.name)));
}

function showEditor(dir, name, loaded) {
  editor.session++;
  Object.assign(editor, {
    open: true, dir, name, path: joinPath(dir, name), saving: false, returnFocus: document.activeElement,
  });
  fillEditor(loaded);
  $('editor-title').textContent = name;
  $('editor-title').title = editor.path;
  $('editor-save').disabled = false;
  setEditorStatus(loaded.creating ? 'New file. It is created when you save.' : '');
  $('editor-dialog').showModal();
  $('editor-text').focus();
}

async function editFile(name) {
  if (state.info.readOnly || editor.open) return;
  const dir = state.path;
  let loaded;
  try {
    loaded = await loadForEdit(dir, name);
  } catch (e) {
    toast(`Can’t edit “${name}”: ${errorMessage(e)}`, 'error');
    return;
  }
  if (editor.open) return; // opened twice in a row
  if (state.path === dir) state.cursor = name; // not if the view moved on while loading
  showEditor(dir, name, loaded);
}

async function newFile() {
  if (state.info.readOnly || editor.open) return;
  const dir = state.path; // the folder it was asked in, whatever the view does while the prompt is open
  const input = $('prompt-input');
  input.placeholder = 'notes.txt';
  let name = await promptDialog('New file', '', 'Create');
  input.placeholder = '';
  if (name === null) return;
  // The editor is only offered for known text extensions, so a name without
  // one gets `.txt`; otherwise the file couldn't be opened here again.
  if (!extOf(name)) name += name.endsWith('.') ? 'txt' : '.txt';
  try {
    const res = await api('POST', '/api/exists', { json: { paths: [joinPath(dir, name)] } });
    if (res.exists[0]) {
      toast(`Could not create file: “${name}” already exists`, 'error');
      return;
    }
  } catch {
    // Not fatal: the first save is `conflict=ask` and answers 409.
  }
  showEditor(dir, name, { text: '', bom: false, eol: '\n', original: null, version: null, creating: true });
}

async function saveEditor({ force = false } = {}) {
  if (!editor.open || editor.saving) return;
  const session = editor.session;
  if (editor.merged && hasConflictMarkers($('editor-text').value)) {
    const ok = await confirmDialog(
      'Unresolved conflicts',
      `“${editor.name}” still has the conflict markers from the merge. Save it anyway?`,
      'Save anyway',
    );
    if (!ok || session !== editor.session || editor.saving) return;
  }
  const value = $('editor-text').value;
  // Untouched: send the bytes exactly as read (keeps mixed line breaks too).
  const body = !editor.creating && editor.original && value === editor.loadedValue
    ? editor.original
    : encodeText(value);
  const params = { path: editor.path };
  if (editor.creating) {
    params.conflict = 'ask';
  } else {
    params.conflict = 'overwrite';
    if (!force && editor.version) {
      params.ifModified = editor.version.modified;
      params.ifSize = editor.version.size;
    }
  }
  editor.saving = true;
  $('editor-save').disabled = true;
  setEditorStatus('Saving…');
  let res = null;
  let failure = null;
  try {
    res = await fetch(apiUrl('/api/upload', params), {
      method: 'PUT', headers: withPassphrase({ 'X-LanShare': '1' }), body: new Blob([body]), cache: 'no-store',
    });
    if (res.status === 401) onUnauthorized();
    if (!res.ok && res.status !== 412) failure = await readError(res);
  } catch {
    failure = 'Network error — is the LanShare server still running?';
  }
  if (session !== editor.session) return; // closed meanwhile
  editor.saving = false;
  $('editor-save').disabled = false;
  if (failure !== null) {
    setEditorStatus(`Not saved: ${failure}`, 'error');
    return;
  }
  if (res.status === 412) {
    await resolveStale();
    return;
  }
  const r = await res.json();
  Object.assign(editor, {
    version: { modified: r.modified, size: r.size }, creating: false, original: body, loadedValue: value,
    merged: false,
  });
  setEditorStatus(`Saved at ${saveTimeFmt.format(new Date())}`);
  if (state.path === editor.dir) {
    state.cursor = editor.name;
    scheduleRefresh();
  }
}

/** The save got 412: someone else changed (or removed) the file. */
async function resolveStale() {
  const session = editor.session;
  setEditorStatus('Not saved: the file changed on disk.', 'warn');
  // A merge needs the file as it is now. If it can't be had (removed, too
  // large, not text any more), only the plain choices are offered.
  let theirs = null;
  editor.saving = true; // no second save while it loads
  try {
    theirs = await loadForEdit(editor.dir, editor.name);
  } catch {
    // keep `theirs` null
  }
  if (session !== editor.session) return;
  editor.saving = false;
  const dlg = $('stale-dialog');
  dlg.querySelector('[data-choice=merge]').hidden = !theirs;
  $('stale-text').textContent = `“${editor.name}” was changed or removed after you opened it. `
    + (theirs ? 'Compare and merge the two versions, overwrite it with your version, ' : 'Overwrite it with your version, ')
    + 'reload the current version (your changes are lost), or download your copy.'
    + ((state.info.trashDays || 0) > 0 ? ' An overwritten version is kept in the trash.' : '');
  for (;;) {
    const choice = await openDialog(dlg, null, { focus: dlg.querySelector('[data-choice=cancel]') });
    if (session !== editor.session) return;
    if (choice === 'overwrite') await saveEditor({ force: true });
    else if (choice === 'reload') await reloadEditor();
    else if (choice === 'download') downloadEditorCopy();
    else if (choice === 'merge' && !(await compareAndMerge(theirs))) continue; // backed out: the choices again
    return;
  }
}

/** A textarea's value for file text: it turns every line break into "\n". */
const asBufferText = (text) => text.replace(/\r\n?/g, '\n');

/** Show their changes and yours, and on request put the merge in the editor.
 *  False if the user went back. */
async function compareAndMerge(theirs) {
  const session = editor.session;
  const ta = $('editor-text');
  const theirsText = asBufferText(theirs.text);
  const chunks = merge3(splitLines(editor.loadedValue), splitLines(ta.value), splitLines(theirsText));
  const conflicts = chunks.filter((c) => c.kind === 'conflict').length;
  const clean = chunks.filter((c) => c.kind !== 'same' && c.kind !== 'conflict').length;
  $('merge-summary').textContent = `Merge cleanly: ${clean}. Overlapping: ${conflicts}.`;
  renderMergeDiff($('merge-diff'), chunks);
  const choice = await openDialog($('merge-dialog'), null, { focus: $('merge-apply') });
  if (session !== editor.session) return true;
  if (choice !== 'apply') return false;
  // The buffer now stands on the version just read, so the next save is
  // conditional on that one: a third writer still gets a 412.
  Object.assign(editor, {
    version: theirs.version, original: theirs.original, bom: theirs.bom, eol: theirs.eol, creating: false,
  });
  ta.value = theirsText;
  editor.loadedValue = ta.value;
  ta.value = mergedText(chunks);
  editor.merged = conflicts > 0;
  ta.setSelectionRange(0, 0);
  ta.scrollTop = 0;
  const at = ta.value.indexOf(CONFLICT_YOURS);
  if (at >= 0) {
    ta.setSelectionRange(at, at + CONFLICT_YOURS.length);
    const lineHeight = parseFloat(getComputedStyle(ta).lineHeight);
    if (lineHeight > 0) ta.scrollTop = Math.max(0, ta.value.slice(0, at).split('\n').length - 3) * lineHeight;
  }
  highlight.refresh();
  ta.focus();
  setEditorStatus(conflicts
    ? `Merged. ${conflicts} overlapping change${conflicts === 1 ? ' is' : 's are'} marked for you to resolve.`
    : 'Merged. Review the result, then save.');
  return true;
}

const MERGE_CONTEXT = 3;
const MERGE_MAX_ROWS = 2000;

/** The merge as rows: unchanged lines (with a little context), then for each
 *  change the lines it replaced and the lines that took their place. */
function renderMergeDiff(box, chunks) {
  const rows = [];
  const row = (cls, tag, text) => rows.push(el('div', { class: `diff-row ${cls}` },
    el('span', { class: 'diff-tag', text: tag }),
    el('span', { class: 'diff-line', text: text.replace(/\n$/, '') })));
  const gap = (n) => rows.push(el('div', { class: 'diff-row diff-gap', text: `… ${n} unchanged line${n === 1 ? '' : 's'} …` }));
  chunks.forEach((c, i) => {
    if (c.kind === 'same') {
      const first = i === 0;
      const last = i === chunks.length - 1;
      const head = first ? 0 : MERGE_CONTEXT;
      const tail = last ? 0 : MERGE_CONTEXT;
      if (c.lines.length <= head + tail + 1) {
        for (const l of c.lines) row('diff-same', '', l);
        return;
      }
      for (const l of c.lines.slice(0, head)) row('diff-same', '', l);
      gap(c.lines.length - head - tail);
      for (const l of c.lines.slice(c.lines.length - tail)) row('diff-same', '', l);
      return;
    }
    const side = c.kind;
    for (const l of c.base) row(`diff-del side-${side}`, '−', l);
    if (c.kind === 'conflict') {
      for (const l of c.ours) row('diff-add side-conflict side-yours', 'Yours +', l);
      for (const l of c.theirs) row('diff-add side-conflict side-theirs', 'Theirs +', l);
    } else {
      const tag = { yours: 'Yours +', theirs: 'Theirs +', both: 'Both +' }[c.kind];
      for (const l of c.lines) row(`diff-add side-${side}`, tag, l);
    }
  });
  const shown = rows.slice(0, MERGE_MAX_ROWS);
  if (rows.length > shown.length) {
    shown.push(el('div', { class: 'diff-row diff-gap', text: `… ${rows.length - shown.length} more lines not shown …` }));
  }
  box.replaceChildren(...shown);
  box.scrollTop = 0;
}

async function reloadEditor() {
  const session = editor.session;
  setEditorStatus('Loading…');
  try {
    const loaded = await loadForEdit(editor.dir, editor.name);
    if (session !== editor.session) return;
    fillEditor(loaded);
    setEditorStatus('Reloaded the current version.');
  } catch (e) {
    if (session === editor.session) setEditorStatus(`Could not reload: ${errorMessage(e)}`, 'error');
  }
}

/** Save the buffer as a download, without touching the share. */
function downloadEditorCopy() {
  const url = URL.createObjectURL(new Blob([encodeText($('editor-text').value)], { type: 'application/octet-stream' }));
  const a = el('a', { href: url, download: editor.name });
  a.hidden = true;
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
}

async function closeEditor() {
  if (!editor.open) return;
  if (editorDirty()) {
    const ok = await confirmDialog('Discard changes?', `Your changes to “${editor.name}” have not been saved.`, 'Discard');
    if (!ok) return;
  }
  editor.open = false;
  editor.session++;
  editor.saving = false;
  $('editor-dialog').close();
  // Don't keep the old text around until the next file has loaded.
  $('editor-text').value = '';
  highlight.clear();
  Object.assign(editor, { loadedValue: '', original: null, version: null, merged: false });
  const back = editor.returnFocus;
  editor.returnFocus = null;
  if (back instanceof HTMLElement && back.isConnected && back !== document.body) back.focus();
  else rowFor(state.cursor)?.focus({ preventScroll: true });
}

/** A refresh of the editor's folder came in: say if the file changed or went away. */
function syncEditorWithListing() {
  if (!editor.open || editor.creating || editor.saving || state.path !== editor.dir) return;
  const e = state.entries.find((x) => x.name === editor.name);
  if (!e || e.kind !== 'file') {
    setEditorStatus('This file was deleted or renamed. Your text is kept; saving asks before writing it again.', 'warn');
  } else if (e.modified !== editor.version.modified || e.size !== editor.version.size) {
    setEditorStatus('This file changed on disk since you opened it.', 'warn');
  } else if ($('editor-status').classList.contains('warn')) {
    setEditorStatus('');
  }
}

/** Colours the editor's text (#131); made in `setupEditor`. */
let highlight;

function setupEditor() {
  const dlg = $('editor-dialog');
  const ta = $('editor-text');
  $('editor-hint').textContent = `${IS_MAC ? '⌘S' : 'Ctrl+S'} saves · Tab inserts a tab, Shift+Tab leaves the text`;
  $('editor-save').addEventListener('click', () => saveEditor());
  $('editor-close').addEventListener('click', () => closeEditor());
  highlight = createHighlighter(ta, $('editor-body'), $('editor-hl-inner'));
  $('editor-wrap').addEventListener('change', (e) => {
    ta.setAttribute('wrap', e.target.checked ? 'soft' : 'off');
    highlight.setWrap(e.target.checked);
  });
  dlg.addEventListener('cancel', (e) => {
    e.preventDefault();
    closeEditor();
  });
  // Some browsers close a modal on a repeated Esc even when `cancel` is
  // prevented: put it back and ask properly.
  dlg.addEventListener('close', () => {
    if (editor.open) {
      dlg.showModal();
      closeEditor();
    }
  });
  dlg.addEventListener('keydown', (e) => {
    const mod = e.ctrlKey || e.metaKey;
    if (mod && !e.altKey && (e.key === 's' || e.key === 'S')) {
      e.preventDefault(); // not the browser's "Save page"
      saveEditor();
    } else if (e.key === 'Tab' && e.target === ta && !mod && !e.shiftKey && !e.altKey) {
      e.preventDefault();
      insertTab(ta);
    } else if (e.key.toLowerCase() === 'z' && e.target === ta && mod && !e.shiftKey && !e.altKey) {
      if (undoTab(ta)) e.preventDefault();
    }
  });
  ta.addEventListener('input', () => {
    if (!tabUndo.applying) tabUndo.step = null;
  });
}

/** WebKit's execCommand('insertText', '\t') sets an inline style, which the
 *  CSP blocks and logs (#170). Safari and every iOS browser are WebKit. */
const IS_WEBKIT = /AppleWebKit/.test(navigator.userAgent) && !/Chrome|Chromium|Edg\//.test(navigator.userAgent);

/** The last tab put in by `setRangeText` (WebKit only), which the browser's own
 *  undo does not know about: `{ start, replaced, value }`. */
const tabUndo = { step: null, applying: false };

function insertTab(ta) {
  // insertText keeps the undo history; setRangeText is the fallback.
  if (!IS_WEBKIT && document.execCommand('insertText', false, '\t')) return;
  const start = ta.selectionStart;
  const replaced = ta.value.slice(start, ta.selectionEnd);
  tabUndo.applying = true;
  ta.setRangeText('\t', start, ta.selectionEnd, 'end');
  ta.dispatchEvent(new Event('input', { bubbles: true }));
  tabUndo.applying = false;
  tabUndo.step = IS_WEBKIT ? { start, replaced, value: ta.value } : null;
}

/** Ctrl+Z straight after such a tab takes it out again. False: leave it to the browser. */
function undoTab(ta) {
  const step = tabUndo.step;
  tabUndo.step = null;
  if (!step || ta.value !== step.value || ta.selectionStart !== step.start + 1 || ta.selectionEnd !== step.start + 1) {
    return false;
  }
  tabUndo.applying = true;
  ta.setRangeText(step.replaced, step.start, step.start + 1, 'select');
  ta.dispatchEvent(new Event('input', { bubbles: true }));
  tabUndo.applying = false;
  return true;
}

// ============================================================ keyboard

function isTyping(e) {
  const t = e.target;
  if (!(t instanceof HTMLElement)) return false;
  if (t.isContentEditable || t.closest('dialog[open]')) return true;
  return !!t.closest('input:not([type=checkbox]), textarea, select');
}

function moveCursor(delta) {
  if (state.view.length === 0) return;
  let i = state.view.findIndex((e) => e.name === state.cursor);
  i = i < 0 ? (delta > 0 ? 0 : state.view.length - 1) : Math.min(state.view.length - 1, Math.max(0, i + delta));
  setCursor(state.view[i].name, true, true);
}

function setupKeyboard() {
  document.addEventListener('keydown', (e) => {
    if (document.querySelector('dialog[open]')) return;
    if (!$('menu').hidden && e.key === 'Escape') {
      closeMenu();
      return;
    }
    if (isTyping(e)) {
      if (e.key === 'Escape' && e.target === $('filter')) {
        $('filter').value = '';
        state.filter = '';
        renderRows({ top: true });
        renderToolbar();
        $('filter').blur();
      }
      return;
    }
    const mod = e.ctrlKey || e.metaKey;
    if ((e.key === 'Enter' || e.key === ' ') && e.target instanceof Element && e.target.closest('button, a')) return;
    const cursorEntry = state.view.find((x) => x.name === state.cursor);
    if (e.key === 'Enter' && !mod) {
      if (cursorEntry) {
        e.preventDefault();
        openEntry(cursorEntry);
      }
    } else if (e.key === 'Backspace' && !mod) {
      e.preventDefault();
      if (state.path) navigate(parentPath(state.path));
    } else if (e.key === 'Delete' || (e.key === 'Backspace' && e.metaKey)) {
      const names = state.selected.size ? [...state.selected] : (cursorEntry ? [cursorEntry.name] : []);
      if (names.length && !state.info.readOnly) {
        e.preventDefault();
        deleteEntries(names);
      }
    } else if (mod && (e.key === 'a' || e.key === 'A')) {
      e.preventDefault();
      selectAll(true);
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      moveCursor(1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      moveCursor(-1);
    } else if (e.key === ' ' && cursorEntry) {
      e.preventDefault();
      toggleSelect(cursorEntry.name, !state.selected.has(cursorEntry.name), e.shiftKey);
    } else if (e.key === 'Escape') {
      if (state.selected.size) selectAll(false);
    } else if (e.key === '/' || (mod && e.key === 'f')) {
      e.preventDefault();
      $('filter').focus();
    } else if (e.key === 'F2' && cursorEntry && !state.info.readOnly) {
      e.preventDefault();
      renameEntry(cursorEntry.name);
    } else if ((e.key === 'e' || e.key === 'E') && !mod && !e.altKey && cursorEntry
      && isEditable(cursorEntry) && !state.info.readOnly) {
      e.preventDefault();
      editFile(cursorEntry.name);
    }
  });
}

// ============================================================ wiring

function setupUi() {
  $('btn-upload').addEventListener('click', () => $('file-input').click());
  $('btn-upload-folder').addEventListener('click', () => $('folder-input').click());
  $('btn-mkdir').addEventListener('click', newFolder);
  $('btn-newfile').addEventListener('click', newFile);
  setupEditor();
  $('btn-refresh').addEventListener('click', () => {
    loadList(state.path, { keepSelection: true });
    loadInfo();
  });
  $('btn-download').addEventListener('click', () => downloadEntries([...state.selected]));
  $('btn-delete').addEventListener('click', () => deleteEntries([...state.selected]));
  $('btn-trash').addEventListener('click', openTrash);
  $('btn-unlock').addEventListener('click', unlock);
  $('trash-list').addEventListener('click', onTrashClick);

  $('file-input').addEventListener('change', (e) => {
    const files = [...e.target.files];
    e.target.value = '';
    enqueueUploads(files.map((f) => ({ file: f, rel: f.name })), [], state.path)
      .catch((err) => toast(`Upload failed: ${errorMessage(err)}`, 'error'));
  });
  $('folder-input').addEventListener('change', (e) => {
    const files = [...e.target.files];
    e.target.value = '';
    const list = [];
    const skipped = new Map(); // ignored folder (rel) → its files
    for (const f of files) {
      const rel = f.webkitRelativePath || f.name;
      const hit = ignoredPrefix(rel);
      if (!hit) list.push({ file: f, rel });
      else if (skipped.has(hit)) skipped.get(hit).push({ file: f, rel });
      else skipped.set(hit, [{ file: f, rel }]);
    }
    list.sort((a, b) => collator.compare(a.rel, b.rel));
    const ignored = ignoredGroup([...skipped.keys()].map(baseName), state.path, async () => ({
      list: [...skipped.values()].flat().sort((a, b) => collator.compare(a.rel, b.rel)),
      emptyDirs: [],
      errors: [],
    }));
    if (list.length === 0 && !ignored) {
      toast('That folder is empty (browsers don’t expose empty folders from the picker — drag it in instead).', 'info');
      return;
    }
    enqueueUploads(list, [], state.path, ignored).catch((err) => toast(`Upload failed: ${errorMessage(err)}`, 'error'));
  });

  $('select-all').addEventListener('change', (e) => selectAll(e.target.checked));
  for (const b of document.querySelectorAll('.sort')) {
    b.addEventListener('click', () => {
      const key = b.dataset.sort;
      if (state.sort.key === key) state.sort.dir *= -1;
      else state.sort = { key, dir: key === 'name' ? 1 : -1 };
      renderRows({ top: true });
      renderToolbar();
    });
  }
  let filterTimer = null;
  $('filter').addEventListener('input', (e) => {
    clearTimeout(filterTimer);
    filterTimer = setTimeout(() => {
      state.filter = e.target.value;
      renderRows({ top: true });
      renderToolbar();
    }, FILTER_DEBOUNCE_MS);
  });

  $('tr-toggle').addEventListener('click', () => {
    const t = $('transfers');
    t.classList.toggle('collapsed');
    $('tr-toggle').setAttribute('aria-expanded', String(!t.classList.contains('collapsed')));
  });
  $('tr-cancel-all').addEventListener('click', cancelAll);
  $('tr-clear').addEventListener('click', clearTransfers);
  $('tr-retry-all').addEventListener('click', () => retryItems(queue.filter((i) => i.status === 'failed')));

  document.addEventListener('click', (e) => {
    if (!$('menu').hidden && !e.target.closest('#menu')) closeMenu();
  });
  window.addEventListener('resize', () => {
    closeMenu();
    // Row height and viewport size may have changed (rotation, breakpoint).
    win.rowH = 0;
    win.headH = 0;
    win.view = null;
    if (state.loaded) renderWindow();
  });
  let scrollQueued = false;
  $('main').addEventListener('scroll', () => {
    closeMenu();
    if (scrollQueued) return;
    scrollQueued = true;
    requestAnimationFrame(() => {
      scrollQueued = false;
      renderWindow();
    });
  }, { passive: true });

  window.addEventListener('beforeunload', (e) => {
    if (isActiveQueue() || editorDirty()) {
      e.preventDefault();
      e.returnValue = '';
    }
  });
  window.addEventListener('hashchange', () => loadList(pathFromHash()));
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') {
      armHideTimer();
      return;
    }
    resumeEvents();
    if (state.loaded) scheduleRefresh();
  });
  // Relative times drift; re-render occasionally.
  setInterval(() => { if (state.loaded && !isActiveQueue()) renderRows({ fresh: true }); }, 60000);
  setInterval(loadInfo, 60000);
}

function init() {
  setupUi();
  setupDragDrop();
  setupKeyboard();
  setLive(false);
  loadInfo();
  loadList(pathFromHash());
}

init();
