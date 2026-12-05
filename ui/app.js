/* ---------- local app, or a remote screen for the PC ----------
   On a remote screen (set up in Settings → Use on another computer) every call and live event goes to the PC over the
   home network; the PC does the work. While the PC can't be reached, the screen makes shorts itself: by hand, and by the
   PC's own autopilot plan for the channels the PC automates (its settings stay the PC's). Otherwise everything runs in
   this app as usual. */
const tauriInvoke = window.__TAURI__.core.invoke, tauriFileSrc = window.__TAURI__.core.convertFileSrc, tauriListen = window.__TAURI__.event.listen;
const REMOTE = (() => { try { return JSON.parse(localStorage.getItem('aiyt-remote') || 'null'); } catch { return null; } })();
// The pairing code is typed once to sign in and never kept; older versions kept it here.
if (REMOTE && 'code' in REMOTE) {
  delete REMOTE.code;
  localStorage.setItem('aiyt-remote', JSON.stringify(REMOTE));
}
const LOCAL_CMDS = new Set(['downloads_scan', 'downloads_read', 'notify', 'remote_status', 'remote_enable', 'remote_reply', 'remote_client', 'remote_login', 'remote_probe', 'remote_models', 'remote_download', 'remote_fallback', 'remote_forward', 'remote_keep_formula', 'remote_writer', 'remote_pc_session', 'remote_upload_queue']);
const remoteBase = () => `http://${REMOTE.host}:47820`;
const SESSION_MS = 12 * 3600 * 1000;
/** The session token while it can still work (the PC ends sessions after 12 hours, or when its app restarts). */
const sessionToken = () => (REMOTE && REMOTE.token && Date.now() - (REMOTE.since || 0) < SESSION_MS ? REMOTE.token : '');
function endSession() {
  REMOTE.token = null;
  localStorage.setItem('aiyt-remote', JSON.stringify(REMOTE));
  checkWhere();
}
const SIGN_IN = 'Not signed in to the PC: enter the pairing code in Settings → Use on another computer';
// Work the PC does when this is its screen; while the PC can't be reached, this computer makes it instead.
const GENERATING = new Set(['generate', 'autopilot', 'auto_run_now', 'story_make', 'story_new', 'make_clips', 'vod_analyze', 'vod_make', 'vod_drafts_export', 'vod_queue_add', 'vod_queue_start', 'vod_make_many', 'flow_plan', 'flow_make', 'rebrand', 'brand_art', 'apply_brand', 'brand_concepts', 'brand_apply', 'quick_batch', 'formula_make', 'director_make', 'news_make', 'retry_job', 'launch_channel', 'faceless_style', 'faceless_rank', 'faceless_drafts', 'faceless_pilot_start', 'faceless_approve']);
// The PC's automation settings stay its own: while it is off nobody changes them here (this Mac runs its copied plan).
const AUTOMATION = new Set(['autopilot', 'auto_run_now', 'autopilot_set', 'autopilot_channel', 'brain_on', 'brain_set', 'brain_think', 'formula_auto', 'set_auto_publish']);
const AUTOMATION_OFF = "Automation runs on the PC. It's off right now; try again when it's back.";
const PC_ONLY = new Set(['save_settings', 'setup_flux', 'setup_gpu_voice', 'setup_story_tools']);
const PC_ONLY_OFF = "Settings and setup live on the PC. It's off right now; try again when it's back.";
// The PC can't be reached (not merely signed out): this computer makes shorts itself until it answers again.
const UNREACHABLE = new Set(['relay', 'pc_off', 'closed', 'error']);
// Only with the PC itself seen down behind a working relay does this Mac automate: otherwise the PC may still be running
// (with its Ollama answering, "closed", its app may be running with remote control off).
const AUTOMATES = new Set(['pc_off']);
const WAITS_CLOSED = "Can't confirm the PC's app is off, so automation waits";
const WAITS_UNSEEN = "Can't see the PC, so automation waits: it may still be running there";
// After a call to the PC failed, only these are tried again here: they only read, so running them twice is harmless.
// Anything else may already have reached the PC, and doing it here too could post or delete twice.
const READS = new Set(['get_settings', 'app_info', 'list_jobs', 'list_channels', 'sync_channels', 'usage_summary', 'list_models', 'kokoro_voices', 'piper_voices', 'gpu_status',
  'auto_status', 'autopilot_status', 'brain_status', 'smart_picks', 'upload_status', 'story_status', 'formula_get', 'live_stats', 'queue_state', 'channels_overview',
  'director_status', 'factory_status', 'news_list', 'mission_get', 'upload_timers', 'flow_list', 'analytics', 'monetization', 'published_status', 'forecast',
  'voice_overview', 'check_update', 'flux_status']);
const OUTCOME_UNKNOWN = "Outcome unknown: the connection to the PC dropped after this was sent, so the PC may have done it. Check once it's back before you try again.";
let fallback = false;
let hideQr = () => {}; // the pairing QR, while it is on screen (Settings)
const clientMode = tauriInvoke('remote_status').then((s) => !!s.client).catch(() => false);
async function invoke(cmd, args = {}, signal) {
  if (LOCAL_CMDS.has(cmd)) return tauriInvoke(cmd, args);
  if (!REMOTE) {
    if (GENERATING.has(cmd) && (await clientMode)) throw 'This computer is set up as a screen for your PC but is not connected to it. Connect in Settings → Use on another computer, or press Disconnect there to work on this computer.';
    return tauriInvoke(cmd, args);
  }
  // Before work is sent the PC must answer now: if it can't, this computer makes it; if it is only signed out, nothing starts.
  if (GENERATING.has(cmd) || !where.state) await checkWhere();
  if (fallback) return onThisMac(cmd, args);
  if (!sessionToken()) throw SIGN_IN;
  let r;
  try {
    r = await fetch(`${remoteBase()}/call`, { method: 'POST', headers: { Authorization: `Bearer ${sessionToken()}`, 'Content-Type': 'application/json' }, body: JSON.stringify({ cmd, args }), signal });
  } catch (e) {
    if (signal && signal.aborted) throw e;
    await checkWhere();
    if (GENERATING.has(cmd)) throw 'The connection to the PC was lost while it worked. The PC may still be making it: check the Library once it is back, before you start it again.';
    if (!READS.has(cmd)) throw OUTCOME_UNKNOWN;
    if (fallback) return onThisMac(cmd, args);
    throw `PC not reachable at ${REMOTE.host}${where.reason ? `: ${where.reason}` : ''}`;
  }
  if (r.status === 401) {
    endSession();
    throw SIGN_IN;
  }
  if (!r.ok) throw `The PC answered: ${await r.text()}`;
  const j = await r.json();
  if (!j.ok) throw j.value;
  if (AUTOMATION.has(cmd)) formulaSynced = 0; // the PC's plan changed: copy it again on the next check
  return j.value;
}
/** The PC is off: this computer does it, by hand only. */
async function onThisMac(cmd, args) {
  if (AUTOMATION.has(cmd)) throw AUTOMATION_OFF;
  if (PC_ONLY.has(cmd)) throw PC_ONLY_OFF;
  return tauriInvoke(cmd, args);
}
const convertFileSrc = (p) => (REMOTE && !fallback ? `${remoteBase()}/file?t=${encodeURIComponent(sessionToken())}&path=${encodeURIComponent(p)}` : tauriFileSrc(p));
const remoteHandlers = {};
let remoteStream = null;
function listen(name, cb) {
  if (!REMOTE) return tauriListen(name, cb);
  // This computer's own events too: the shorts it makes while the PC is off.
  tauriListen(name, (e) => cb({ payload: e.payload, here: true }));
  (remoteHandlers[name] ||= []).push(cb);
  if (!remoteStream) openRemoteStream();
  return Promise.resolve(() => {});
}
/** The PC's live events (log lines, queue, jobs changing…) over one long request; reconnects by itself. */
async function openRemoteStream() {
  remoteStream = true;
  for (;;) {
    try {
      if (!sessionToken()) throw new Error('signed out');
      const r = await fetch(`${remoteBase()}/events?t=${encodeURIComponent(sessionToken())}`);
      if (r.status === 401) {
        endSession();
        throw new Error('signed out');
      }
      const reader = r.body.getReader(), dec = new TextDecoder();
      let buf = '';
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let i;
        while ((i = buf.indexOf('\n\n')) >= 0) {
          const chunk = buf.slice(0, i);
          buf = buf.slice(i + 2);
          const data = chunk.split('\n').filter((l) => l.startsWith('data: ')).map((l) => l.slice(6)).join('');
          if (!data) continue;
          try {
            const e = JSON.parse(data);
            (remoteHandlers[e.event] || []).forEach((cb) => cb({ payload: e.payload }));
            tauriInvoke('remote_forward', { event: e.event, payload: e.payload ?? null }).catch(() => {}); // to the phones signed in here
          } catch { /* a malformed line is skipped */ }
        }
      }
    } catch { /* PC asleep or restarting: try again */ }
    await new Promise((res) => setTimeout(res, 3000));
  }
}
// Calls from a remote screen (or a phone) run here exactly like a click in this window: on a screen, where its own
// clicks go (the PC, or this computer while the PC is off).
tauriListen('remote-call', async (e) => {
  const { id, cmd, args } = e.payload || {};
  // Rust already allows only the app's own screen commands; never plugin or remote-control commands either way.
  if (typeof cmd !== 'string' || /[:|]/.test(cmd) || LOCAL_CMDS.has(cmd)) return tauriInvoke('remote_reply', { id, ok: false, value: 'not available' });
  try {
    tauriInvoke('remote_reply', { id, ok: true, value: (await (cmd === 'remote_where' ? whereNow() : invoke(cmd, args || {}))) ?? null });
  } catch (err) {
    tauriInvoke('remote_reply', { id, ok: false, value: String(err) });
  }
});

const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => [...el.querySelectorAll(s)];
// Everything from YouTube or an AI is untrusted: escape before it touches innerHTML.
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const num = (n) => new Intl.NumberFormat('en', { notation: 'compact' }).format(n || 0);
const fmt = (d) => d.toLocaleString([], { weekday: 'short', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
const splitTags = (s) => s.split(',').map((t) => t.trim()).filter(Boolean);
const toLocalInput = (d) => new Date(d.getTime() - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16);
// AI JSON is not guaranteed to have the shape we asked for.
const arr = (x) => (Array.isArray(x) ? x : []);
const mmss = (s) => `${Math.floor(s / 60)}:${String(Math.round(s % 60)).padStart(2, '0')}`;

/* Redraws that run on timers and live events write only what changed: the same text or markup leaves the DOM alone,
   so hover, focus, open menus and details, text selection and images survive the refresh. */
function setText(el, s) {
  s = String(s ?? '');
  if (!el || el.textContent === s) return;
  const t = el.firstChild;
  if (t && t.nodeType === 3 && !t.nextSibling) t.data = s; // same text node: a countdown ticks without replacing it
  else el.textContent = s;
}
const setAttr = (el, k, v) => el && el.getAttribute(k) !== v && el.setAttribute(k, v);
// A box, tick or choice changed by hand since the last redraw: the markup no longer says what is on screen.
const edited = (el) => $$('input, select, textarea', el).some((i) => (['checkbox', 'radio'].includes(i.type) ? i.checked !== i.defaultChecked
  : i.tagName === 'SELECT' ? i.selectedIndex !== Math.max(0, [...i.options].findIndex((o) => o.defaultSelected)) : i.value !== i.defaultValue));
function setHTML(el, html) {
  if (!el || (el._html === html && !edited(el))) return;
  el.innerHTML = html;
  el._html = html;
}
const fromHTML = (html) => {
  const t = document.createElement('template');
  t.innerHTML = html.trim();
  return t.content.firstElementChild;
};
/** Keyed redraw of a list: `items` is [[key, html]], one root element each. Unchanged items stay as they are; a changed
    one is replaced, keeping which of its details were open and where focus was; new ones are added, gone ones removed. */
function patchList(box, items, empty = '') {
  if (!items.length) return setHTML(box, empty);
  if (box._html !== undefined) {
    box.textContent = ''; // was the empty note or a wholesale redraw
    box._html = undefined;
  }
  for (const el of [...box.children]) if (el._key === undefined) el.remove();
  const old = new Map([...box.children].map((el) => [el._key, el]));
  const want = new Set(items.map(([k]) => k));
  for (const [k, el] of old) if (!want.has(k)) el.remove();
  items.forEach(([key, html], i) => {
    let el = old.get(key);
    if (!el || el._h !== html) {
      const next = fromHTML(html);
      next._key = key;
      next._h = html;
      if (el) {
        const open = $$('details', el).map((d) => d.open);
        $$('details', next).forEach((d, n) => n < open.length && (d.open = open[n]));
        const focusable = (x) => $$('button, input, select, textarea, a, [tabindex]', x);
        const f = el.contains(document.activeElement) ? focusable(el).indexOf(document.activeElement) : -1;
        el.replaceWith(next);
        if (f >= 0) focusable(next)[f]?.focus({ preventScroll: true });
      }
      el = next;
    }
    if (box.children[i] !== el) box.insertBefore(el, box.children[i] || null);
  });
}

const WRITERS = [
  { v: 'gemini', name: 'Gemini API', sub: 'Uses your Gemini key' },
  { v: 'claude', name: 'Claude', sub: 'Pro / Max subscription', tool: 'claude' },
  { v: 'codex', name: 'ChatGPT', sub: 'Plus / Pro via Codex', tool: 'codex' },
  { v: 'opencode', name: 'OpenCode', sub: 'Zen / Go or linked accounts', tool: 'opencode' },
  { v: 'ollama', name: 'Ollama', sub: 'Free, runs on this PC', tool: 'ollama' },
];
const VISUALS = [['pexels', 'Pexels stock video'], ['pixabay', 'Pixabay stock video'], ['ai', 'AI images (Gemini, paid key)'], ['gradient', 'Animated gradient']];

let settings = {}, info = { tools: {} }, jobs = [], selected = new Set(), filter = 'all', busy = false, comments = [], modalJob = null;

/* ---------- basics ---------- */
function toast(msg, isErr) {
  const t = document.createElement('div');
  t.className = 'toast' + (isErr ? ' err' : '');
  t.textContent = msg;
  $('#toasts').append(t);
  setTimeout(() => t.remove(), isErr ? 9000 : 4000);
}

// Making/uploading shorts uses the CPU, GPU and your upload quota, so those wait their turn in the app's queue
// (one at a time, for any channel). Everything else (research, trends, analytics, previews…) runs alongside.
const HEAVY = new Set(['generate', 'autopilot', 'upload', 'make_clips', 'vod_analyze', 'vod_make', 'vod_drafts_export', 'vod_make_many', 'retry_job', 'auto_run_now', 'story_make', 'quick_batch', 'formula_make', 'flow_make']);
let heavyRunning = 0;
async function call(cmd, args = {}, { quiet } = {}) {
  const heavy = HEAVY.has(cmd);
  if (heavy) heavyRunning++;
  try {
    return await invoke(cmd, args);
  } catch (e) {
    const s = String(e);
    if (!quiet && !(cancelling && s.includes('cancelled')) && !s.includes('removed from the queue')) toast(s, true);
    throw e;
  } finally {
    if (heavy) heavyRunning--;
  }
}

// Each line is added on its own (the log is not rewritten per line), and it follows new lines only while you are at the
// bottom: scrolled up to read, it stays where you are and keeps your selection.
let logLen = 0;
function log(m) {
  const p = $('#log'), atEnd = p.scrollHeight - p.scrollTop - p.clientHeight < 24;
  p.append(`${m}\n`);
  logLen += m.length + 1;
  if (logLen > 80000) logLen = (p.textContent = p.textContent.slice(-60000)).length;
  if (atEnd) p.scrollTop = p.scrollHeight;
  setText($('#lastLog'), m);
}

/* ---------- queue window: every task on every channel ---------- */
let qState = [];
const since = (t) => mmss(Math.max(0, Date.now() / 1000 - t));
function renderQwin() {
  const run = qState.find((t) => t.started_at), waiting = qState.length - (run ? 1 : 0);
  $('#activity').classList.toggle('idle', !qState.length && !running);
  setText($('#qRunTitle'), run ? `${run.label}${run.channel_title ? ` · ${run.channel_title}` : ''}` : running ? 'Working…' : 'Ready');
  setText($('#qWait'), waiting ? `+${waiting} waiting` : '');
  $('#qWait').classList.toggle('hidden', !waiting);
  // Keyed, and the 5-second "running 1:23" tick only rewrites that line: a ✕ under the pointer is never swapped out.
  patchList($('#qList'), qState.map((t) => [t.id, `<div class="qitem${t.started_at ? ' run' : ''}"><span class="qdot"></span><div class="grow"><b>${esc(t.label)}</b>
      <small>${esc(t.channel_title || 'This channel')} · <span data-since="${t.started_at || t.queued_at}" data-verb="${t.started_at ? 'running' : 'waiting'}"></span></small></div>
      ${t.started_at ? '' : `<button class="ghost small" data-qrm="${t.id}" title="Take it out of the queue" aria-label="Take ${esc(t.label)} out of the queue">✕</button>`}</div>`]));
  $$('#qList [data-since]').forEach((el) => setText(el, `${el.dataset.verb} ${since(+el.dataset.since)}`));
  if (!run && !running) setText($('#lastLog'), 'Nothing running.');
  else if ($('#lastLog').textContent === 'Nothing running.') setText($('#lastLog'), 'Working… (open the activity log for every step)');
  $('#spinner').classList.toggle('hidden', !run && !running);
  updateCancel();
  renderQueue();
}
listen('queue-state', (e) => {
  qState = arr(e.payload);
  renderQwin();
});
invoke('queue_state').then((q) => ((qState = arr(q)), renderQwin())).catch(() => {});
setInterval(() => qState.length && renderQwin(), 5000);
$('#qList').onclick = (e) => {
  const b = e.target.closest('[data-qrm]');
  if (b) call('queue_remove', { id: +b.dataset.qrm }).then(() => toast('Taken out of the queue'));
};
$('#btnLog').onclick = (e) => {
  e.stopPropagation();
  $('#log').classList.toggle('hidden');
  $('#log').scrollTop = $('#log').scrollHeight;
};
// Starts as a slim pill (it must not cover the page); click it to see the whole queue.
$('#activity').classList.toggle('min', localStorage.getItem('aiyt-qmin') !== '0');
// Pages keep this much room at the bottom (style.css --qwin-room): opened or growing, it never hides a page's last button.
new ResizeObserver(([e]) => {
  const room = `${Math.ceil(e.target.getBoundingClientRect().height) + 18}px`; // + its 18px gap to the window's edge
  if (document.documentElement.style.getPropertyValue('--qwin-room') !== room) document.documentElement.style.setProperty('--qwin-room', room);
}).observe($('#activity'));

/** Background work: spinner while anything runs; only the clicked button waits, the rest of the app stays usable. */
let cancelling = false, running = 0;
function updateCancel() {
  // Cancel stops the running task (the queue then carries on with the next one).
  const show = qState.some((t) => t.started_at);
  $('#btnCancel').classList.toggle('hidden', !show);
  if (!show) cancelling = false;
  if (show && !cancelling) $('#btnCancel').disabled = false;
}
async function task(label, fn) {
  const btn = document.activeElement?.tagName === 'BUTTON' ? document.activeElement : null;
  if (btn?.dataset.running) return toast('That is already running', true);
  if (btn) {
    btn.dataset.running = '1';
    btn.disabled = true;
  }
  running++;
  busy = true;
  if (!heavyRunning) cancelling = false;
  renderQwin();
  log(label);
  try {
    await flushSave();
    return await fn();
  } catch (e) {
    if (!cancelling && e !== 'deleted') log('✖ ' + e);
  } finally {
    running--;
    busy = running > 0;
    if (btn) {
      delete btn.dataset.running;
      btn.disabled = false;
    }
    if (cancelling && !heavyRunning) {
      log('■ Cancelled. Unfinished shorts are in the Library: press Retry to continue or Delete to start over.');
      cancelling = false;
      loadJobs();
    }
    if (!heavyRunning) {
      queue = { index: 0, total: 0, id: null };
      renderQueue();
    }
    loadUsage(false);
    renderQwin();
  }
}

$('#btnCancel').onclick = (e) => {
  e.stopPropagation(); // don't toggle the queue window
  cancelling = true;
  e.currentTarget.disabled = true;
  log('Cancelling…');
  invoke('cancel_task');
};

// Results and problems pop up as toasts; every step stays in the queue window's activity log.
const TOASTED = /^\s*(✔|✖|⏳|💬|⚙|■|🔥)/;
listen('log', (e) => {
  log(REMOTE ? `${e.here ? 'Mac' : 'PC'} · ${e.payload}` : e.payload);
  if (TOASTED.test(e.payload)) toast(e.payload.trim(), e.payload.trim().startsWith('✖'));
  if (busy || qState.length) refreshSoon(); // step progress lives in each job's file
});
listen('usage-changed', () => loadUsage(false));
let refreshTimer, queue = { index: 0, total: 0, id: null };
function refreshSoon() {
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(async () => {
    await loadJobs();
    renderQueue();
  }, 400);
}
listen('queue', (e) => {
  queue = e.payload;
  renderQueue();
});
/** Overall bar: finished items plus the current item's step fraction. */
function renderQueue() {
  const show = qState.some((t) => t.started_at) && queue.total > 0 && queue.index < queue.total;
  $('#qbar').classList.toggle('hidden', !show);
  $('#qtext').classList.toggle('hidden', !show);
  if (!show) return;
  const cur = jobs.find((j) => j.id === queue.id);
  const frac = cur && cur.steps ? cur.step / cur.steps : 0;
  $('#qfill').style.width = `${Math.round((100 * (queue.index + frac)) / queue.total)}%`;
  $('#qtext').textContent = `${queue.index + 1} of ${queue.total}${cur && cur.steps ? ` · step ${cur.step}/${cur.steps}` : ''}`;
}
listen('jobs-changed', () => loadJobs());

function show(page) {
  if (page !== 'settings') hideQr();
  $$('nav button').forEach((b) => b.classList.toggle('active', b.dataset.page === page));
  $$('.page').forEach((p) => p.classList.toggle('active', p.id === 'page-' + page));
  tickTimers(); // countdowns on the page just opened start from the right time, not blank
  if (page === 'library' || page === 'published') loadJobs();
  if (page === 'published') loadYtState();
  if (page === 'analytics') {
    loadAll();
    loadMon().then(renderMonetization);
    loadForecast();
    loadFormula();
  }
  if (page === 'stories') loadStories();
  if (page === 'flow') {
    loadFlow();
    loadFactory();
  }
  if (page === 'news') openNews();
  if (page === 'director') loadDirector();
}
$$('nav button').forEach((b) => (b.onclick = () => show(b.dataset.page)));
$('#channel').onclick = () => show('settings');
$('#activityBar').onclick = () => localStorage.setItem('aiyt-qmin', $('#activity').classList.toggle('min') ? '1' : '0');
document.addEventListener('click', (e) => {
  const a = e.target.closest('[data-link]');
  if (a) {
    e.preventDefault();
    call('open_link', { url: a.dataset.link });
  }
});

/* ---------- where the work runs ---------- */
let where = { state: '', reason: '' }, whereChecking = null, lastSignIn = '', pcSessionSent = null;
/** Looks for the PC (every 15 s, when the window gets focus, and before work is sent) and shows where the work runs. */
function checkWhere() {
  whereChecking ||= (async () => {
    const was = where.state, wasHere = fallback;
    if (!REMOTE) {
      where = (await clientMode) ? { state: 'signin', reason: 'set up as a screen for the PC, but not connected: nothing runs on this Mac' } : { state: 'mac', reason: '' };
      // A Mac by itself: what it makes with ("" on a PC, which keeps its own badge text).
      if (where.state === 'mac') where.engines = await tauriInvoke('engines_here').catch(() => '');
    } else {
      where = await tauriInvoke('remote_probe', { host: REMOTE.host, token: sessionToken() }).catch((e) => ({ state: 'error', reason: String(e) }));
      if (where.state === 'expired') endSession();
    }
    // Only a screen paired with its PC stands in for it (aiyt-remote is written by a sign-in and removed by Disconnect),
    // even after its session ended. A PC that answers but wants a sign-in gets one; nothing expired is ever sent to it.
    const here = !!REMOTE && UNREACHABLE.has(where.state);
    // Rust lets this computer work only while the window says so; work already running here finishes here.
    // Rust also asks the PC itself (through the same address) right before its autopilot makes or posts anything.
    if (here && (!fallback || where.state !== was)) fallback = !!(await tauriInvoke('remote_fallback', { on: true, host: REMOTE.host, state: where.state }).catch(() => false));
    if (!here && (fallback || !was)) {
      fallback = false;
      await tauriInvoke('remote_fallback', { on: false, host: REMOTE ? REMOTE.host : null, state: where.state }).catch(() => {});
    }
    // A phone signed in here sees the PC's pictures and videos through this Mac while the PC answers (Rust keeps the
    // session in memory and sends it only to the PC).
    const pcSession = where.state === 'pc' && sessionToken() ? `${REMOTE.host} ${sessionToken()}` : '';
    if (REMOTE && pcSession !== pcSessionSent) {
      pcSessionSent = pcSession;
      await tauriInvoke('remote_pc_session', { host: REMOTE.host, token: pcSession ? sessionToken() : '' }).catch(() => {});
    }
    renderWhere();
    if ((was && was !== 'pc' && where.state === 'pc') || fallback !== wasHere || (fallback && AUTOMATES.has(was) !== AUTOMATES.has(where.state))) {
      loadJobs();
      loadRemote();
      if (pilotShown()) loadPilot();
    }
    if (where.state !== 'pc') formulaSynced = 0;
    else if (!formulaSyncing && Date.now() - formulaSynced > 10 * 60000) formulaSyncing = syncFormula().finally(() => (formulaSyncing = null));
  })().finally(() => (whereChecking = null));
  return whereChecking;
}
function renderWhere() {
  const el = $('#where'), w = where, gpu = w.gpu ? w.gpu.name || (w.gpu.nvidia ? 'NVIDIA GPU' : '') : '';
  const text = w.state === 'pc' ? `Running on PC · ${w.host || 'PC'} via ${REMOTE.host}${gpu ? ` · ${gpu}` : ''}`
    : fallback ? 'PC is off · making on this Mac (ChatGPT/Claude/local text, Kokoro, Whisper, stock/ChatGPT pictures)'
    : w.state === 'mac' ? `Running on this Mac${w.engines ? ` · ${w.engines}` : ''}`
    : w.state ? `Not running on the PC: ${['signin', 'expired'].includes(w.state) && lastSignIn ? lastSignIn : w.reason}` : 'Checking where it runs…';
  setAttr(el, 'class', `where ${w.state === 'pc' || (w.state === 'mac' && !fallback) ? 'on' : fallback ? 'here' : w.state ? 'off' : ''}`);
  setAttr(el, 'title', w.state === 'pc' ? 'Every job is done by the PC; this Mac only shows the screens'
    : fallback ? `${w.reason}. What you make now is made on this Mac and stays in its Library; ${AUTOMATES.has(w.state) ? "the autopilot runs here by the PC's plan for the channels the PC automates" : w.state === 'closed' ? "automation waits, since it can't confirm the PC's app is off" : "automation waits, since the PC can't be seen and may still be running"}, and work goes back to the PC as soon as it answers${sessionToken() ? '' : ' (sign in again then: this session ended)'}`
    : w.state === 'mac' ? 'This computer does the work itself (not connected to a PC)' : 'Nothing is sent to the PC and nothing runs on this Mac until the PC answers again');
  setText($('#whereText'), text);
}

/** For a phone signed in here (remote_where): where its work runs right now, and who writes this Mac's scripts while
    the PC is off (the choice only: auto, codex, claude or ollama). */
async function whereNow() {
  const w = await whereRuns();
  const writer = await tauriInvoke('remote_writer', {}).catch(() => 'auto');
  return { ...w, writer: ['auto', 'codex', 'claude', 'ollama'].includes(writer) ? writer : 'auto' };
}
async function whereRuns() {
  if (REMOTE) {
    if (!where.state) await checkWhere();
    const gpu = where.gpu ? where.gpu.name || (where.gpu.nvidia ? 'NVIDIA GPU' : '') : '';
    if (where.state === 'pc') return { state: 'pc', host: where.host || REMOTE.host, gpu, reason: '' };
    if (fallback) return { state: 'mac', host: (await tauriInvoke('app_info').catch(() => ({}))).host || 'this Mac', gpu: '', reason: where.reason };
    return { state: 'off', host: REMOTE.host, gpu: '', reason: where.reason };
  }
  if (await clientMode) return { state: 'off', host: '', gpu: '', reason: 'set up as a screen for the PC, but not connected' };
  const [me, g] = await Promise.all([tauriInvoke('app_info'), tauriInvoke('gpu_status')]);
  return { state: me.os === 'macos' ? 'mac' : 'pc', host: me.host || '', gpu: g.name || (g.nvidia ? 'NVIDIA GPU' : ''), reason: '' };
}

/** While connected: the PC's formula, lessons and autopilot plan for every channel on both computers, kept here so
    what this Mac makes while the PC is off follows them. A failed or empty answer never replaces a good copy. */
let formulaSynced = 0, formulaSyncing = null;
async function syncFormula() {
  formulaSynced = Date.now();
  const [mine, pc, ap] = await Promise.all([tauriInvoke('list_channels'), invoke('list_channels'), invoke('autopilot_status')]).catch(() => []);
  if (!mine || !pc) return (formulaSynced = 0);
  const tz = ap && ap.settings ? ap.settings.tz_offset_min : null;
  for (const c of arr(mine.channels).filter((m) => arr(pc.channels).some((p) => p.id === m.id))) {
    if (where.state !== 'pc') return;
    const f = await invoke('formula_get', { id: c.id }).catch(() => null);
    // An older PC ignores the channel asked for and answers for its own active channel.
    const formula = f && (f.channel === c.id || (!f.channel && c.id === pc.active)) ? f : null;
    const b = await invoke('brain_status', { id: c.id }).catch(() => null);
    const brain = b && b.brain ? { adopted: b.brain.adopted, dropped: b.brain.dropped, mix: b.brain.mix, locked: b.brain.locked, next_test: b.brain.next_test, test_ideas: b.brain.test_ideas } : null;
    const plan = b && b.id === c.id && tz != null ? { on: b.on, target: b.target, making_hours: b.making_hours, posting_hours: b.posting_hours, running: b.running, auto_publish: b.auto_publish, story: b.story, faceless: !!b.faceless, tz_offset_min: tz } : null;
    await tauriInvoke('remote_keep_formula', { id: c.id, formula, brain, plan }).catch(() => {});
  }
}
setInterval(checkWhere, 15000);
window.addEventListener('focus', () => checkWhere());

/** Where a short was made and with what, from what the PC recorded (or, for older shorts, the PC's settings now). */
function madeLine(j) {
  const here = j.mac_auto ? 'Autopilot, made on the Mac' : REMOTE && !fallback ? 'PC' : 'Mac';
  if (j.made_with) return `<div class="ran" title="Made on ${esc(j.made_on)}">${here} · ${esc(j.made_with)}</div>`;
  const v = settings.voice === 'kokoro' ? `Kokoro ${settings.kokoro_voice}` : settings.voice === 'piper' ? `Piper ${settings.piper_voice}` : settings.voice || '';
  const p = { ai: settings.image_model === 'gemini' ? 'Gemini images' : 'FLUX', pexels: 'Pexels', pixabay: 'Pixabay', gradient: 'gradient' }[settings.visuals] || '';
  const ai = String(j.ai || '').split(',')[0].trim() || settings.writer || '';
  return `<div class="ran" title="This short does not record its engines (made before v0.7.17): writer from its AI calls, voice and pictures from ${REMOTE ? "the PC's" : 'the'} settings now">${here} · ${esc([ai, v, p].filter(Boolean).join(' · '))}</div>`;
}

/* ---------- use on another computer ---------- */
async function loadRemote() {
  if (REMOTE) {
    $('#rmBanner').classList.remove('hidden');
    const pcName = fallback ? 'the PC' : info.host || REMOTE.host;
    $('#rmBanner').innerHTML = `<span class="ellip">Screen for <b>${esc(pcName)}</b></span><button class="ghost small" id="btnRmLeave">Disconnect</button>`;
    $('#btnRmLeave').onclick = leaveRemote;
    // This screen can still let a phone in: the phone's buttons go where this screen's do.
    $('#rmOnHead').textContent = 'Your phone';
    $('#rmOnText').textContent = 'Let my phone connect to this Mac';
    $('#rmOn').setAttribute('aria-label', 'Let my phone connect to this Mac');
    const st = await tauriInvoke('remote_status').catch(() => ({}));
    $('#rmOn').checked = !!st.enabled;
    $('#rmInfo').innerHTML = st.enabled
      ? `On. On your phone enter: address <b>${arr(st.addresses).map(esc).join(' or ') || 'this Mac\'s network address'}</b> and this Mac's pairing code. ${st.running ? '' : '<br><b>Restart the app to start it.</b>'}<br>The phone's buttons run where this Mac's do: on the PC, or on this Mac while the PC is off. Turning this off and on makes a new code (the old one stops working).`
      : 'Off. Turn it on to get a pairing code for your phone (this Mac has its own code, apart from the PC\'s).';
    $('#rmClient').innerHTML = fallback
      ? `The PC is off, so this Mac makes what you ask for, and runs the PC's autopilot plan for the channels it automates. Work goes back to it through ${esc(REMOTE.host)} as soon as it answers. <button class="ghost small" id="btnRmLeave2">Disconnect</button>`
      : sessionToken()
      ? `Connected to <b>${esc(pcName)}</b> through ${esc(REMOTE.host)}. <button class="ghost small" id="btnRmLeave2">Disconnect</button>`
      : `Signed out of ${esc(REMOTE.host)}. Enter the pairing code to sign in again.<label class="lbl">Pairing code</label><input id="rmCode2" autocomplete="off" placeholder="xxxxx-xxxxx-xxxxx-xxxxx" /><div class="row end" style="margin-top:8px"><button class="ghost small" id="btnRmLeave2">Disconnect</button><button class="primary" id="btnRmAgain">Sign in</button></div>`;
    $('#btnRmLeave2').onclick = leaveRemote;
    $('#btnRmAgain') && ($('#btnRmAgain').onclick = () => connectTo(REMOTE.host, $('#rmCode2').value.trim().toLowerCase()));
    $('#rmWriterBox').classList.remove('hidden');
    $('#rmWriter').value = await tauriInvoke('remote_writer', {}).catch(() => 'auto');
    $('#rmModels').classList.remove('hidden');
    const m = await tauriInvoke('remote_models', { host: REMOTE.host }).catch(() => null);
    $('#rmModels').textContent = !m ? 'Ollama on PC unreachable'
      : `OpenCode models on PC: ${arr(m.models).join(', ') || 'none'} · loaded: ${arr(m.loaded).map((x) => `${x.name} (${x.gpu}% GPU)`).join(', ') || 'none'}`;
    return;
  }
  const st = await tauriInvoke('remote_status').catch(() => ({}));
  // A Mac by itself writes with the writer picked for it here (ChatGPT, then Claude, then local), as while a PC is off.
  if (!where.state) await checkWhere();
  if (where.engines) {
    $('#rmWriterBox').classList.remove('hidden');
    $('#rmWriterLabel').textContent = 'On this Mac, write scripts with';
    $('#rmWriter').value = await tauriInvoke('remote_writer', {}).catch(() => 'auto');
  }
  $('#rmOn').checked = !!st.enabled;
  $('#rmInfo').innerHTML = st.enabled
    ? `On. On the other computer enter: address <b>${arr(st.addresses).map(esc).join(' or ') || 'this PC\'s network address'}</b> and your pairing code. ${st.running ? '' : '<br><b>Restart the app to start it.</b>'}<br>Windows may ask to allow AIYT Studio on <b>private networks</b>: allow it. Turning this off and on makes a new code (the old one stops working).`
    : 'Off. Turn it on to get a pairing code for your Mac.';
}
$('#rmWriter').onchange = async (e) => {
  const w = await tauriInvoke('remote_writer', { writer: e.target.value }).catch((err) => (toast(String(err), true), null));
  if (w) {
    e.target.value = w;
    toast(`${REMOTE ? 'When the PC is off, this' : 'This'} Mac writes with ${e.target.selectedOptions[0].textContent.replace(/ \(.*/, '')}`);
    if (!REMOTE) checkWhere();
  }
};
async function leaveRemote() {
  localStorage.removeItem('aiyt-remote');
  await tauriInvoke('remote_client', { on: false }).catch(() => {});
  location.reload();
}
$('#rmOn').onchange = async (e) => {
  const st = await tauriInvoke('remote_enable', { on: e.target.checked }).catch((err) => (toast(String(err), true), null));
  if (st && st.code) {
    const host = arr(st.addresses).find((a) => /^\d{1,3}(\.\d{1,3}){3}$/.test(a));
    const qr = host ? '<div class="row qr-row"><button class="ghost small" id="rmQrBtn" aria-expanded="false" aria-controls="rmQr">Show QR</button><span class="muted small">Scan it with your phone instead of typing the address and code.</span></div><div id="rmQr" class="qr hidden"></div>' : '';
    $('#rmInfo').innerHTML = (REMOTE
      ? `Pairing code (shown once, type it on your phone): <b class="code">${esc(st.code)}</b><br>Address: <b>${arr(st.addresses).map(esc).join(' or ')}</b><br>macOS may ask to allow incoming connections for AIYT Studio: allow it.`
      : `Pairing code (shown once, type it on the other computer): <b class="code">${esc(st.code)}</b><br>Address: <b>${arr(st.addresses).map(esc).join(' or ')}</b><br>Windows may ask to allow AIYT Studio on <b>private networks</b>: allow it.`) + qr;
    if (host) armQr(`aiyt://pair?host=${encodeURIComponent(host)}&code=${encodeURIComponent(st.code)}&role=${(await clientMode) ? 'mac' : 'pc'}`);
  } else loadRemote();
};
/** The pairing QR for the code just shown: drawn only when you press Show QR, kept nowhere but on screen, and gone when
    you hide it, leave Settings, or the code changes (the block is redrawn). */
function armQr(link) {
  const btn = $('#rmQrBtn'), box = $('#rmQr');
  hideQr = () => {
    box.innerHTML = '';
    box.classList.add('hidden');
    btn.textContent = 'Show QR';
    btn.setAttribute('aria-expanded', 'false');
  };
  btn.onclick = () => {
    if (!box.classList.contains('hidden')) return hideQr();
    box.innerHTML = qrSvg(link, 200);
    box.classList.remove('hidden');
    btn.textContent = 'Hide QR';
    btn.setAttribute('aria-expanded', 'true');
  };
}
$('#btnRmConnect') && ($('#btnRmConnect').onclick = () => connectTo($('#rmHost').value.trim().replace(/^https?:\/\//, '').replace(/[:/].*$/, ''), $('#rmCode').value.trim().toLowerCase()));
async function connectTo(host, code) {
  if (!/^[0-9a-zA-Z.-]+$/.test(host) || !code) return toast('Enter the PC\'s address and the pairing code', true);
  try {
    const token = await tauriInvoke('remote_login', { host, code });
    const r = await fetch(`http://${host}:47820/call`, { method: 'POST', headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' }, body: JSON.stringify({ cmd: 'app_info', args: {} }) });
    const j = await r.json();
    if (!j.ok) return toast(String(j.value), true);
    localStorage.setItem('aiyt-remote', JSON.stringify({ host, token, since: Date.now() }));
    await tauriInvoke('remote_client', { on: true });
    toast(`Connected to ${j.value.host || host}`);
    setTimeout(() => location.reload(), 600);
  } catch (err) {
    lastSignIn = /wrong pairing|too many/.test(String(err)) ? String(err) : '';
    renderWhere();
    toast(String(err).includes('pairing') || String(err).includes('reach') ? String(err) : `Can't connect to ${host}: ${err}`, true);
  }
}

/* ---------- platform (Windows / macOS) ---------- */
const isMac = () => info.os === 'macos';
/** Mac wording and options: Apple's video encoder, the Mac voice, no NVIDIA GPU pack. */
function applyPlatform() {
  if (!isMac()) return;
  const opt = (sel, v) => $(`${sel} option[value="${v}"]`);
  $$('[data-setting="voice"] option[value="local"]').forEach((o) => (o.textContent = 'macOS voice (basic)'));
  if (opt('[data-setting="gpu_encode"]', 'auto')) opt('[data-setting="gpu_encode"]', 'auto').textContent = 'GPU (Apple VideoToolbox) if available';
  if (opt('[data-setting="kokoro_device"]', 'gpu')) opt('[data-setting="kokoro_device"]', 'gpu').remove();
  const gpuRow = $('#btnGpuSetup') && $('#btnGpuSetup').closest('div');
  if (gpuRow) gpuRow.classList.add('hidden');
  if (opt('#confettiPref', 'system')) opt('#confettiPref', 'system').textContent = 'Follow the system "reduce motion"';
  $$('option').forEach((o) => (o.textContent = o.textContent.replace('on this PC', 'on this Mac')));
}

/* ---------- settings (autosave) ---------- */
let saveTimer;
function saveSoon() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => call('save_settings', { settings }), 400);
}
async function flushSave() {
  clearTimeout(saveTimer);
  if (REMOTE && fallback) return; // settings live on the PC: while it is off, work here goes ahead without saving them
  await call('save_settings', { settings });
}

function syncSetting(k) {
  $$(`[data-setting="${k}"]`).forEach((el) => {
    if (el !== document.activeElement) el.value = String(settings[k] ?? '');
  });
  if (k === 'writer') {
    renderWriters();
    if (typeof renderSwap === 'function' && usage) renderSwap();
  }
  if (k === 'seconds') $('#secondsOut').textContent = `${settings.seconds}s`;
}

function bindSettings() {
  $$('.writer-select').forEach((s) => (s.innerHTML = WRITERS.map((w) => `<option value="${w.v}">${w.name}</option>`).join('')));
  $$('.visuals-select').forEach((s) => (s.innerHTML = VISUALS.map(([v, n]) => `<option value="${v}">${n}</option>`).join('')));
  $$('[data-setting]').forEach((el) => {
    const k = el.dataset.setting;
    el.value = String(settings[k] ?? '');
    const update = () => {
      const cur = settings[k]; // keep the type serde expects (number, bool or text)
      settings[k] = typeof cur === 'number' || el.type === 'range' ? Number(el.value) : typeof cur === 'boolean' ? el.value === 'true' : el.value;
      syncSetting(k);
      saveSoon();
    };
    el.addEventListener('input', update);
    el.addEventListener('change', update);
  });
  syncSetting('seconds');
}

function renderWriters() {
  $('#writerCards').innerHTML = WRITERS.map((w) => {
    const ok = !w.tool || info.tools[w.tool];
    const state = w.tool ? (ok ? '● installed' : '○ not installed') : '● API';
    return `<button data-w="${w.v}" class="${settings.writer === w.v ? 'active' : ''}"><b>${w.name}</b><small>${w.sub}</small>
      <small style="color:${ok ? 'var(--ok)' : 'var(--warn)'}">${state}</small></button>`;
  }).join('');
  $$('#writerCards button').forEach((b) => (b.onclick = () => {
    settings.writer = b.dataset.w;
    syncSetting('writer');
    saveSoon();
  }));
}

async function refreshChannel() {
  info = await call('app_info');
  let name = 'YouTube not connected';
  if (info.connected) name = await call('yt_channel', {}, { quiet: true }).catch((e) => (/quota/i.test(String(e)) ? 'YouTube quota used up (resets 10:00)' : /reach|network|timed out|dns/i.test(String(e)) ? 'YouTube unreachable' : 'Reconnect YouTube'));
  $('#channel').classList.toggle('on', info.connected);
  $('#channelName').textContent = name;
  $('#ytStatus').textContent = info.connected ? `Connected: ${name}` : 'Not connected';
  $('#btnDisconnect').classList.toggle('hidden', !info.connected);
  $('#btnConnect').textContent = info.connected ? 'Reconnect' : 'Connect YouTube';
  $('#outDir').textContent = `Shorts are saved in ${info.out_dir}`;
  renderWriters();
  applyPlatform();
  loadRemote();
  if (!info.tools.ffmpeg) toast(`FFmpeg was not found. Install it with: ${isMac() ? 'brew install ffmpeg-full' : 'winget install Gyan.FFmpeg'}`, true);
  else if (isMac() && !info.tools.whisper) toast('For subtitles and the story voice check, also install Whisper: brew install whisper-cpp', true);
}

$('#btnConnect').onclick = async () => {
  await flushSave();
  toast('Finish signing in in your browser…');
  try {
    toast(`Connected to ${await call('yt_connect')}`);
  } catch {}
  refreshChannel().then(loadLive);
};
$('#btnDisconnect').onclick = async () => {
  await call('yt_disconnect');
  refreshChannel().then(loadLive);
};

/* ---------- scheduling helpers ---------- */
function slots(startStr, perDay, n) {
  const start = new Date(startStr);
  if (isNaN(start)) return [];
  const gap = (24 / perDay) * 3600e3;
  return Array.from({ length: n }, (_, i) => new Date(start.getTime() + i * gap));
}
function validSlots(d) {
  if (!d.length || d[0] < Date.now() + 20 * 60e3) {
    toast('Pick a first post time at least 20 minutes from now', true);
    return false;
  }
  return true;
}
function defaultStart() {
  const d = new Date(Date.now() + 2 * 3600e3);
  d.setMinutes(0, 0, 0);
  return toLocalInput(d);
}

/* ---------- create ---------- */
$('#btnGenerate').onclick = () => {
  const topics = $('#topics').value.split('\n').map((s) => s.trim()).filter(Boolean);
  if (!topics.length) return toast('Write at least one topic', true);
  task(`Generating ${topics.length} short(s)…`, async () => {
    const ids = await call('generate', { topics, tags: splitTags($('#createTags').value) });
    toast(`Finished ${ids.length} short(s). Open the Library to review.`);
  });
};

/* ---------- autopilot ---------- */
let apMode = 'schedule';
$$('#apMode button').forEach((b) => (b.onclick = () => {
  apMode = b.dataset.mode;
  $$('#apMode button').forEach((x) => x.classList.toggle('active', x === b));
  $('#apSchedule').classList.toggle('hidden', apMode !== 'schedule');
  $('#apNow').classList.toggle('hidden', apMode !== 'now');
  renderSlots();
}));
function renderSlots() {
  const n = Math.min(30, Math.max(0, +$('#apCount').value || 0));
  const s = apMode === 'schedule' ? slots($('#apStart').value, +$('#apPerDay').value, n) : [];
  $('#apSlots').innerHTML = s.map((d, i) => `<span>#${i + 1} · ${esc(fmt(d))}</span>`).join('');
}
['#apCount', '#apStart', '#apPerDay'].forEach((s) => ['input', 'change'].forEach((ev) => $(s).addEventListener(ev, renderSlots)));

$('#btnAutopilot').onclick = () => {
  const niche = $('#apNiche').value.trim();
  if (!niche) return toast('Enter a niche (or find one on the Niche research page)', true);
  const count = Math.max(1, Math.min(30, +$('#apCount').value || 1));
  let sl = [], privacy = '';
  if (apMode !== 'none' && !info.connected) return toast('Connect YouTube in Settings first', true);
  if (apMode === 'schedule') {
    const d = slots($('#apStart').value, +$('#apPerDay').value, count);
    if (!validSlots(d)) return;
    sl = d.map((x) => x.toISOString());
  }
  if (apMode === 'now') privacy = $('#apPrivacy').value;
  task(`Autopilot: ${count} shorts about “${niche}”`, async () => {
    const n = await call('autopilot', { niche, count, slots: sl, privacy });
    toast(`Autopilot finished: ${n}/${count} done`);
  });
};

/* ---------- research ---------- */
const good = { high: 'good', medium: 'mid', low: 'bad' }, easy = { low: 'good', medium: 'mid', high: 'bad' };
$('#btnSuggest').onclick = () => task('Asking the AI for niches…', async () => {
  const r = await call('suggest_niches');
  const list = arr(r.niches);
  $('#niches').innerHTML = list.map((n, i) => `<div class="niche"><b>${esc(n.name)}</b><p>${esc(n.why)}</p>
    <div class="row"><span class="badge ${good[n.rpm] || ''}">RPM ${esc(n.rpm)}</span><span class="badge ${easy[n.competition] || ''}">Competition ${esc(n.competition)}</span></div>
    <ul>${arr(n.examples).map((x) => `<li>${esc(x)}</li>`).join('')}</ul><button data-i="${i}">Research this niche</button></div>`).join('');
  $$('#niches button').forEach((b) => (b.onclick = () => {
    $('#rsNiche').value = list[b.dataset.i].name;
    $('#btnResearch').click();
  }));
  log('Niche ideas ready');
});

$('#btnResearch').onclick = () => {
  const niche = $('#rsNiche').value.trim();
  if (!niche) return toast('Enter a niche', true);
  const count = Math.max(3, Math.min(30, +$('#rsCount').value || 10));
  task(`Researching “${niche}”…`, async () => {
    const r = await call('research', { niche, count });
    renderResearch(r, niche);
    log('Research ready');
  });
};

function renderResearch(r, niche) {
  const tags = arr(r.tags), ideas = arr(r.ideas), vids = arr(r.top_videos), top = arr(r.top_tags);
  $('#rsResult').innerHTML = `
    <div class="grid2"><div class="card"><h3>Verdict</h3><p>${esc(r.verdict)}</p></div><div class="card"><h3>Angle to stand out</h3><p>${esc(r.angle)}</p></div></div>
    <div class="card"><div class="row between"><h3>Video ideas</h3><div class="row"><button class="ghost" id="rsAll">Select all</button>
      <button id="rsAuto">Autopilot this niche</button><button class="primary" id="rsCreate">Create selected</button></div></div>
      <div class="ideas">${ideas.map((x, i) => `<label><input type="checkbox" value="${i}" checked><span>${esc(x)}</span></label>`).join('')}</div></div>
    <div class="card"><div class="row between"><h3>Recommended tags</h3><button class="ghost" id="rsCopy">Copy all</button></div>
      <div id="rsTags">${tags.map((t) => `<span class="chip">${esc(t)}</span>`).join('')}</div><p class="note">${arr(r.hashtags).map(esc).join(' ')}</p></div>
    ${top.length ? `<div class="card"><h3>Tags today's top Shorts use</h3><div id="rsTop">${top.map((t) => `<span class="chip" title="${t.count} videos · ${num(t.views)} views">${esc(t.tag)}</span>`).join('')}</div></div>` : ''}
    ${vids.length ? `<div class="card"><h3>Top Shorts this month</h3><table>${vids.slice(0, 15).map((v) => `<tr><td><a data-link="${esc(v.url)}">${esc(v.title)}</a> <span class="muted small">· ${esc(v.channel)}</span></td><td>${num(v.views)} views</td></tr>`).join('')}</table></div>` : `<p class="note">Connect YouTube in Settings to ground research in live data from this month's top Shorts.</p>`}`;
  $('#rsCopy').onclick = () => navigator.clipboard.writeText(tags.join(', ')).then(() => toast('Tags copied'));
  $$('#rsResult .chip').forEach((c) => (c.onclick = () => navigator.clipboard.writeText(c.textContent).then(() => toast(`Copied “${c.textContent}”`))));
  $('#rsAll').onclick = () => $$('#rsResult .ideas input').forEach((c) => (c.checked = true));
  $('#rsAuto').onclick = () => {
    $('#apNiche').value = niche;
    show('autopilot');
  };
  $('#rsCreate').onclick = () => {
    const picked = $$('#rsResult .ideas input:checked').map((c) => ideas[c.value]);
    if (!picked.length) return toast('Select at least one idea', true);
    task(`Generating ${picked.length} short(s)…`, async () => {
      await call('generate', { topics: picked, tags });
      toast('Done. Open the Library to review.');
    });
  };
}

/* ---------- library ---------- */
async function loadJobs() {
  jobs = await call('list_jobs', {}, { quiet: true }).catch(() => []);
  renderJobs();
  renderCap();
}
const uploadable = (j) => j.video && !j.video_id && j.busy == null && !['generating', 'queued'].includes(j.status);
const canPin = (j) => j.video_id && j.comment_id && j.comment_id !== 'unavailable';
function subline(j) {
  if (j.busy && j.status !== 'generating') return `Uploading: ${j.busy}`;
  if (j.pending_upload && !j.video_id) return 'Waiting for YouTube’s daily upload limit; uploads automatically';
  if (j.status === 'scheduled') return `Goes live ${fmt(new Date(j.publish_at))}`;
  if (j.status === 'uploaded') return `On YouTube · ${j.privacy}`;
  if (j.status === 'failed') return j.error;
  if (j.status === 'generating') return j.stage || 'Generating…';
  if (j.status === 'queued') return 'Waiting in the queue';
  if (j.status === 'flow') return flowBusy.get(j.id) || 'Waiting on the Flow page';
  if ((j.mac_auto || j.by_hand) && j.error && !j.video_id) return j.error;
  return `Made ${fmt(new Date(j.created * 1000))}`;
}
const PUBLISHED = ['uploaded', 'scheduled'];
let pubFilter = 'all';
const armed = new Map(); // short id -> when its "Sure?" ends
const isArmed = (id) => (armed.get(id) || 0) > Date.now();
/** Deletes a short, also while it is being sent, made or uploaded (that stops). First press asks. */
async function removeJob(id, redraw) {
  if (!isArmed(id)) {
    armed.set(id, Date.now() + 4000);
    setTimeout(redraw, 4100);
    return redraw();
  }
  armed.delete(id);
  gone.add(id);
  sending.get(id)?.abort();
  try {
    await call('delete_job', { id });
    flowNames.delete(id);
    flowSay(id, '');
    toast('Deleted. You can upload it again');
  } catch {
    gone.delete(id); // still there
  }
  loadFlow();
  loadJobs();
}
/** On YouTube once, but removed there. */
const offYt = (j) => !!j.video_id && (j.removed || ['missing', 'deleted'].includes((ytState[j.video_id] || {}).state));
function jobCard(j) {
  return `<div class="job ${selected.has(j.id) ? 'sel' : ''}" data-id="${esc(j.id)}">
    <div class="thumb" data-act="open">${j.thumb ? `<img src="${esc(convertFileSrc(j.thumb))}" loading="lazy" alt="">` : j.status === 'generating' ? '<span class="spinner"></span>' : 'No preview'}
      ${uploadable(j) ? `<input type="checkbox" data-act="sel" title="Select" ${selected.has(j.id) ? 'checked' : ''}>` : ''}
      <span class="badge ${esc(j.status)}">${esc(j.status === 'uploaded' ? 'live' : j.status === 'draft' ? 'ready' : j.status === 'flow' ? 'needs clips' : j.status)}</span></div>
    <div class="meta"><div class="title">${esc(j.title)}</div>
      ${j.status === 'generating' && j.steps ? `<div class="prog"><div class="meter"><i style="width:${Math.round((100 * j.step) / j.steps)}%"></i></div>Step ${j.step}/${j.steps} · ${esc(j.stage)}</div>` : `<div class="sub">${esc(subline(j))}</div>`}
      ${j.pending_upload && !j.video_id ? `<div class="sub up-cd" data-upcd="${esc(j.channel_id || '')}"></div>` : ''}
      ${ytLine(j)}
      ${j.status !== 'flow' && j.status !== 'queued' ? madeLine(j) : ''}
      ${j.issues && j.issues.length && !j.video_id ? `<details class="card-issues"><summary><span class="badge ${arr(j.issues).some((i) => (i.severity || i.level) === 'blocker') ? 'bad' : 'mid'}">${arr(j.issues).length} pre-flight note(s)</span></summary>${issueList(j.issues)}</details>` : ''}
      ${j.quality && j.quality.total != null && !j.video_id ? `<span class="badge ${j.quality.total >= 80 ? 'good' : 'mid'}" title="${esc(j.quality.weak || '')}">score ${esc(j.quality.total)}</span>` : ''}
      ${j.tokens ? `<div class="tok" title="${esc(j.ai)} · ${j.ai_calls} AI calls">${num(j.tokens)} tokens</div>` : ''}
      <div class="acts">${j.status === 'failed' ? '<button data-act="retry">Retry</button>' : ''}${j.video_id ? '<button data-act="yt">YouTube</button>' : ''}${canPin(j) ? '<button data-act="pin" title="YouTube does not let apps pin comments: this opens the comment in YouTube Studio">Pin</button>' : ''}<button data-act="folder">Folder</button>${offYt(j) ? '<button data-act="again" class="primary" title="Puts it back in the Library with its title, description and tags">Upload again</button>' : ''}${j.video_id && !offYt(j) ? '' : `${j.busy != null ? '<button data-act="stop" title="Stop it and keep it in the Library">Stop</button>' : ''}<button data-act="del" class="danger">${isArmed(j.id) ? 'Sure?' : 'Delete'}</button>`}</div></div></div>`;
}
function renderJobs() {
  for (const id of [...selected]) if (!jobs.some((j) => j.id === id && uploadable(j))) selected.delete(id);
  setText($('#selCount'), `${selected.size} selected`);
  // Library = work in progress and ready-to-post; Published = on YouTube (kept apart so nothing gets posted twice).
  const lib = jobs.filter((j) => !PUBLISHED.includes(j.status) && (filter === 'all' || j.status === filter || (filter === 'progress' && ['queued', 'generating'].includes(j.status))));
  const pub = jobs.filter((j) => PUBLISHED.includes(j.status) && (pubFilter === 'all' || j.status === pubFilter));
  // Keyed: while a short is being made only its own card changes; the others keep their pictures, open notes and focus.
  patchList($('#jobs'), lib.map((j) => [j.id, jobCard(j)]), `<div class="empty">${jobs.length ? 'Nothing here. Published shorts are on the Published page.' : 'No shorts yet. Make one on the Create page or start Autopilot.'}</div>`);
  patchList($('#pubJobs'), pub.map((j) => [j.id, jobCard(j)]), '<div class="empty">Nothing published yet. Upload or schedule shorts from the Library.</div>');
  tickTimers();
  loadMacQueue();
}
/** While the Library shows the PC's shorts, what this Mac still has queued for YouTube's daily limit (it uploads them
    itself once the limit clears: the PC has no copy). */
let macQueue = [], macQueueAt = 0;
async function loadMacQueue() {
  const box = $('#macQueue');
  if (!REMOTE || fallback) return box.classList.contains('hidden') || box.classList.add('hidden');
  if (Date.now() - macQueueAt > 30000) {
    macQueueAt = Date.now();
    macQueue = arr(await tauriInvoke('remote_upload_queue').catch(() => []));
    macQueue.forEach((q) => (q.at = Date.now() + q.left * 1000));
  }
  box.classList.toggle('hidden', !macQueue.length || fallback);
  setHTML(box, macQueue.length ? `<b>On this Mac: ${macQueue.length} short${macQueue.length > 1 ? 's' : ''} waiting for YouTube's daily upload limit</b>${macQueue.map((q) => `<div class="sub">${esc(q.title || q.id)} <span class="muted">· ${esc(q.channel || '')}${q.autopilot ? " · the Mac's autopilot: posts only while the PC is off, else it waits for you" : ''}</span> · <span data-macat="${q.at}"></span></div>`).join('')}` : '');
  tickTimers();
}
$$('#pubFilter button').forEach((b) => (b.onclick = () => {
  pubFilter = b.dataset.f;
  $$('#pubFilter button').forEach((x) => x.classList.toggle('active', x === b));
  renderJobs();
}));
$$('#libFilter button').forEach((b) => (b.onclick = () => {
  filter = b.dataset.f;
  $$('#libFilter button').forEach((x) => x.classList.toggle('active', x === b));
  renderJobs();
}));
$('#jobs').onclick = $('#pubJobs').onclick = async (e) => {
  const el = e.target.closest('[data-act]'), card = e.target.closest('.job');
  if (!el || !card) return;
  const id = card.dataset.id, j = jobs.find((x) => x.id === id), act = el.dataset.act;
  if (act === 'sel') {
    el.checked ? selected.add(id) : selected.delete(id);
    return renderJobs();
  }
  if (act === 'open') return openModal(j);
  if (act === 'folder') return call('open_job_folder', { id });
  if (act === 'yt') return call('open_link', { url: `https://youtube.com/shorts/${j.video_id}` });
  if (act === 'pin') {
    toast('In YouTube Studio: find the comment from your channel, click ⋮ and choose Pin');
    return call('open_link', { url: `https://studio.youtube.com/video/${j.video_id}/comments` });
  }
  if (act === 'again') return task('Getting it ready to upload again…', async () => {
    await call('reupload', { id });
    await loadJobs();
    show('library');
    toast('Back in the Library: check its title and tags, tick it and upload');
  });
  if (act === 'retry') return task(`Retrying “${j.title}”…`, () => call('retry_job', { id }));
  if (act === 'stop') {
    await call('stop_job', { id });
    return toast('Stopping… it stays in the Library');
  }
  if (act === 'del') return removeJob(id, renderJobs);
};
$('#btnDelUnfinished').onclick = async () => {
  const look = await call('delete_unfinished', { delete: false }).catch((e) => (toast(String(e), true), null));
  if (!look) return;
  const found = arr(look.found), skipped = arr(look.skipped);
  if (!found.length) return toast(skipped.length ? `Nothing to delete: ${skipped.length} kept (${skipped[0].why})` : 'No failed or unfinished shorts on this channel');
  const failed = found.filter((f) => f.kind === 'failed').length, unfinished = found.length - failed;
  const list = found.slice(0, 12).map((f) => `• ${f.title}`).join('\n') + (found.length > 12 ? `\n…and ${found.length - 12} more` : '');
  const kept = skipped.length ? `\n\nKept (${skipped.length}): ${skipped.slice(0, 3).map((k) => `${k.title}: ${k.why}`).join('; ')}${skipped.length > 3 ? '…' : ''}` : '';
  if (!confirm(`Delete ${found.length} short${found.length > 1 ? 's' : ''} from this channel's Library (${failed} failed, ${unfinished} never finished)? Their files go; nothing on YouTube changes.\n\n${list}${kept}`)) return;
  const r = await call('delete_unfinished', { delete: true }).catch((e) => (toast(String(e), true), null));
  if (!r) return;
  toast(`Deleted ${r.deleted} short${r.deleted === 1 ? '' : 's'}${arr(r.skipped).length ? `; kept ${arr(r.skipped).length} (${arr(r.skipped)[0].why})` : ''}`);
};
$('#btnOpenOut').onclick = () => call('open_job_folder', { id: '' });

function selectedJobs() {
  return jobs.filter((j) => selected.has(j.id) && uploadable(j)).sort((a, b) => a.created - b.created);
}
$('#btnUploadNow').onclick = () => {
  const js = selectedJobs();
  if (!js.length) return toast('Tick the shorts you want to upload first', true);
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  const privacy = $('#libPrivacy').value;
  task(`Uploading ${js.length} short(s)…`, async () => {
    const n = await call('upload', { items: js.map((j) => ({ id: j.id, privacy, publish_at: null })) });
    toast(`Uploaded ${n}/${js.length}`);
    selected.clear();
  });
};
$('#btnSchedule').onclick = () => {
  const js = selectedJobs();
  if (!js.length) return toast('Tick the shorts you want to schedule first', true);
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  const d = slots($('#libStart').value, +$('#libPerDay').value, js.length);
  if (!validSlots(d)) return;
  task(`Scheduling ${js.length} short(s)…`, async () => {
    const n = await call('upload', { items: js.map((j, i) => ({ id: j.id, privacy: 'private', publish_at: d[i].toISOString() })) });
    toast(`Scheduled ${n}/${js.length}. YouTube will publish them on time.`);
    selected.clear();
  });
};

/* ---------- preview / edit modal ---------- */
const canWrite = (j) => j.status === 'draft' && !j.video_id && !j.pending_upload && j.busy == null;
function openModal(j) {
  modalJob = j;
  $('#mAbout').value = '';
  $('#mWriteRow').classList.toggle('hidden', !canWrite(j));
  const v = $('#mVideo');
  j.video ? (v.src = convertFileSrc(j.video)) : v.removeAttribute('src');
  $('#mTitle').value = j.title || '';
  $('#mDesc').value = j.description || '';
  $('#mTags').value = (j.tags || []).join(', ');
  $('#mPack').innerHTML = packHtml(j);
  $('#mStatus').className = `badge ${j.status}`;
  $('#mStatus').textContent = j.status;
  $('#mError').textContent = j.error || (j.video_id ? 'Already on YouTube: edit it in YouTube Studio.' : '');
  $('#mYoutube').classList.toggle('hidden', !j.video_id);
  $('#mDownload').classList.toggle('hidden', !REMOTE || fallback || !j.video);
  $('#mSave').classList.toggle('hidden', !!j.video_id || j.description == null);
  $('#modal').classList.remove('hidden');
}
/** The rest of the publishing package: other titles to pick, first comment, cover, disclosure, category, score. */
function packHtml(j) {
  const q = j.quality && j.quality.total != null ? j.quality : null;
  const line = (k, v) => (v ? `<div><b>${k}</b> ${esc(v)}</div>` : '');
  const titles = arr(j.titles).filter((t) => typeof t === 'string');
  return (titles.length ? `<div><b>Titles</b> ${titles.map((t) => `<button class="chip" data-title="${esc(t)}" title="Use this title">${esc(t)}</button>`).join('')}</div>` : '')
    + line('First comment', j.comment) + line('Cover', j.cover) + line('Disclosure', j.disclosure) + line('Category', j.category)
    + (q ? `<div><b>Score</b> ${esc(q.total)} of 100 <span class="muted">${Object.entries(q.parts || {}).map(([k, v]) => `${esc(k.replace('_', ' '))} ${esc(v)}`).join(' · ')}</span>${q.weak ? `<br><span class="muted">${esc(q.weak)}</span>` : ''}</div>` : '');
}
$('#mPack').onclick = (e) => {
  const b = e.target.closest('[data-title]');
  if (b && !$('#mSave').classList.contains('hidden')) $('#mTitle').value = b.dataset.title;
};
function closeModal() {
  const v = $('#mVideo');
  v.pause();
  v.removeAttribute('src');
  v.load();
  $('#modal').classList.add('hidden');
}
$('#mClose').onclick = closeModal;
$('#modal').onclick = (e) => e.target.id === 'modal' && closeModal();
document.addEventListener('keydown', (e) => e.key === 'Escape' && closeModal());
$('#mWrite').onclick = () => {
  const id = modalJob.id;
  return task('Writing titles, description and tags…', async () => {
    await call('write_package', { id, about: $('#mAbout').value.trim() });
    await loadJobs();
    const j = jobs.find((x) => x.id === id);
    if (!j || modalJob.id !== id || $('#modal').classList.contains('hidden')) return;
    modalJob = j;
    $('#mTitle').value = j.title || '';
    $('#mDesc').value = j.description || '';
    $('#mTags').value = (j.tags || []).join(', ');
    $('#mPack').innerHTML = packHtml(j);
    toast('Written and saved: change anything you like');
  });
};
$('#mSave').onclick = async () => {
  await call('save_job_meta', { id: modalJob.id, title: $('#mTitle').value, description: $('#mDesc').value, tags: splitTags($('#mTags').value) });
  toast('Saved');
  closeModal();
  loadJobs();
};
$('#mDownload').onclick = () => {
  const j = modalJob, name = String(j.title || j.id).slice(0, 80);
  task('Saving the video to this Mac…', () => saveToMac([[j.video, `${name}.mp4`], ...(j.thumb ? [[j.thumb, `${name} cover.jpg`]] : [])]));
};
$('#mYoutube').onclick = () => call('open_link', { url: `https://youtube.com/shorts/${modalJob.video_id}` });

/* ---------- comments ---------- */
function renderComments() {
  $('#btnPostAll').classList.toggle('hidden', !comments.some((c) => c.draft));
  $('#commentList').innerHTML = comments.length
    ? comments.map((c, i) => `<div class="card comment" data-i="${i}"><div><div class="who">${esc(c.author)}</div><div class="vid">on “${esc(c.video_title)}”</div><div class="text">${esc(c.text)}</div></div>
      <div><textarea rows="3" placeholder="No reply suggested (spam or nothing to say). Write one or skip.">${esc(c.draft)}</textarea>
      <div class="row end"><button class="ghost" data-act="skip">Skip</button><button class="primary" data-act="post">Post reply</button></div></div></div>`).join('')
    : '<div class="empty">No comments waiting. Press “Fetch &amp; draft replies”.</div>';
}
$('#btnComments').onclick = () => {
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  task('Fetching comments…', async () => {
    comments = await call('fetch_comments');
    renderComments();
    log(comments.length ? `${comments.length} comments need a reply` : 'No new comments');
  });
};
$('#commentList').onclick = async (e) => {
  const act = e.target.dataset.act, card = e.target.closest('.comment');
  if (!act || !card) return;
  const c = comments[card.dataset.i];
  e.target.disabled = true;
  try {
    if (act === 'post') {
      await call('reply_comment', { id: c.id, text: $('textarea', card).value });
      toast('Reply posted');
    } else await call('skip_comment', { id: c.id });
    comments = comments.filter((x) => x !== c);
    renderComments();
  } catch {
    e.target.disabled = false;
  }
};
$('#btnPostAll').onclick = async () => {
  let n = 0;
  for (const card of $$('#commentList .comment')) {
    const c = comments[card.dataset.i], text = $('textarea', card).value.trim();
    if (!text) continue;
    try {
      await call('reply_comment', { id: c.id, text });
      c.done = true;
      n++;
    } catch {
      break;
    }
  }
  comments = comments.filter((c) => !c.done);
  renderComments();
  toast(`Posted ${n} replies`);
};

/* ---------- clips ---------- */
let clipSrc = 'youtube', clipList = [], clipPicked = new Set(), vod = null;
const CLIP_NOTES = {
  youtube: 'Only videos marked Creative Commons (CC BY) are shown. They may be reused, even commercially, with credit, which is added to the description automatically. YouTube still expects real changes before reused footage can earn: every clip gets a new hook, AI intro, subtitles and framing. Review each one before posting.',
  twitch: 'Twitch clips belong to the streamer. Only use them with permission (many streamers welcome clippers) or from your own channel. Needs a free Twitch app in Settings.',
  link: 'Paste Twitch or Kick clip links (or YouTube videos you have rights to), one per line. Only use clips you have permission to use.',
  vod: 'Streams and videos of up to about 10 hours, one at a time or several at once (Several videos: they wait in the video queue below and are looked at one after another). Find clips reads the sound, chat replay, captions, scene changes and on-screen HUD text to rank moments by fit, without AI, and never downloads a whole video. Clip only your own footage, Creative Commons (CC BY) from YouTube, or a file the creator gave you: the reason is checked, kept with each clip and credited in its description.',
};
const linkItems = () => $('#clipLinks').value.split('\n').map((s) => s.trim()).filter(Boolean).map((url) => ({ url, title: '', channel: '' }));
function updateClipSel() {
  $('#clipSel').textContent = `${clipSrc === 'link' ? linkItems().length : clipPicked.size} selected`;
}
function setClipSrc(src) {
  clipSrc = src;
  $$('#clipSrc button').forEach((b) => b.classList.toggle('active', b.dataset.src === src));
  $('#srcYoutube').classList.toggle('hidden', src !== 'youtube');
  $('#srcTwitch').classList.toggle('hidden', src !== 'twitch');
  $('#srcLink').classList.toggle('hidden', src !== 'link');
  $('#srcVod').classList.toggle('hidden', src !== 'vod');
  if (src === 'vod') vodForm();
  $('#vodBox').classList.toggle('hidden', src !== 'vod' || !vod);
  if (src === 'vod') vqLoadList();
  renderVq();
  $('#clipBar').classList.toggle('hidden', src === 'vod');
  $('#permRow').classList.toggle('hidden', src === 'youtube' || src === 'vod');
  $('#clipResults').classList.toggle('hidden', src === 'link' || src === 'vod');
  $('#clipFilters').classList.toggle('hidden', src === 'link' || src === 'vod');
  $('#fLen').disabled = src !== 'youtube';
  clipNext = '';
  $('#clipNote').textContent = CLIP_NOTES[src];
  clipList = [];
  clipPicked.clear();
  renderClips();
  updateClipSel();
}
$$('#clipSrc button').forEach((b) => (b.onclick = () => setClipSrc(b.dataset.src)));
$('#clipLinks').addEventListener('input', updateClipSel);

let clipQuery = '', clipNext = '';
// YouTube's language field is often empty: fall back to "title is plain English characters".
const isEnglish = (c) => (c.language ? c.language.startsWith('en') : /^[\x20-\x7E’‘“”–—…|•]*$/.test(c.title || ''));
const likeRate = (c) => (c.views ? (c.likes || 0) / c.views : 0);
const SORTS = {
  smart: (a, b) => isEnglish(b) - isEnglish(a) || b.views - a.views || (b.likes || 0) - (a.likes || 0) || (b.comments || 0) - (a.comments || 0),
  views: (a, b) => b.views - a.views,
  likes: (a, b) => (b.likes || 0) - (a.likes || 0),
  ratio: (a, b) => likeRate(b) - likeRate(a),
  comments: (a, b) => (b.comments || 0) - (a.comments || 0),
  new: (a, b) => new Date(b.published || 0) - new Date(a.published || 0),
  long: (a, b) => b.duration - a.duration,
  short: (a, b) => a.duration - b.duration,
};
/** Filtered + sorted view; keeps each video's index in clipList so selections survive re-sorting. */
function visibleClips() {
  const min = +$('#fMin').value || 0, english = $('#fEnglish').checked, fresh = $('#fFresh').checked;
  return clipList
    .map((c, i) => ({ c, i }))
    .filter(({ c }) => (!english || isEnglish(c)) && c.views >= min && (!fresh || !c.used_secs))
    .sort((x, y) => (SORTS[$('#fSort').value] || SORTS.smart)(x.c, y.c));
}
function renderClips() {
  const vis = visibleClips();
  $('#clipResults').innerHTML = vis.length
    ? vis.map(({ c, i }) => `<div class="job clip ${clipPicked.has(i) ? 'sel' : ''}" data-i="${i}">
      <div class="thumb" data-act="pick">${c.thumb ? `<img src="${esc(c.thumb)}" loading="lazy" alt="">` : ''}
        <input type="checkbox" data-act="pick" ${clipPicked.has(i) ? 'checked' : ''}><span class="badge ${c.source === 'youtube' ? 'uploaded' : 'scheduled'}">${esc(c.license)}</span>
        ${c.language ? `<span class="lang">${esc(c.language.slice(0, 2))}</span>` : ''}<span class="dur">${mmss(c.duration || 0)}</span></div>
      <div class="meta"><div class="title">${esc(c.title)}</div>
        <div class="sub">${esc(c.channel)}${c.published ? ` · ${esc(new Date(c.published).toLocaleDateString())}` : ''}</div>
        <div class="stats"><span><b>${num(c.views)}</b> views</span>${c.source === 'youtube' ? `<span><b>${num(c.likes)}</b> likes</span><span><b>${num(c.comments)}</b> comments</span>` : ''}
          ${c.used_secs ? `<span class="usedchip" title="Already made into shorts; new shorts from this video use other parts">Used ${mmss(c.used_secs)} of ${mmss(c.duration || 0)}</span>` : ''}</div>
        <div class="acts"><button data-act="watch">Watch</button></div></div></div>`).join('')
    : `<div class="empty">${clipList.length ? `None of the ${clipList.length} videos match these filters. Loosen them above.` : 'Search above to find videos you can clip.'}</div>`;
  $('#btnMore').classList.toggle('hidden', !(clipSrc === 'youtube' && clipNext));
}
['#fSort', '#fMin', '#fEnglish', '#fFresh'].forEach((s) => ['input', 'change'].forEach((ev) => $(s).addEventListener(ev, renderClips)));
$('#fLen').onchange = () => clipQuery && $('#btnCc').click();
$('#clipResults').onclick = (e) => {
  const el = e.target.closest('[data-act]'), card = e.target.closest('.clip');
  if (!el || !card) return;
  const i = +card.dataset.i;
  if (el.dataset.act === 'watch') return call('open_link', { url: clipList[i].url });
  clipPicked.has(i) ? clipPicked.delete(i) : clipPicked.add(i);
  renderClips();
  updateClipSel();
};
function showClips(list, next = '') {
  clipList = arr(list);
  clipNext = next;
  clipPicked = new Set();
  renderClips();
  updateClipSel();
  log(clipList.length ? `Found ${clipList.length} videos (${visibleClips().length} match your filters)` : 'No matching videos found');
}
const searchOpts = (page = '') => ({ order: 'viewCount', duration: $('#fLen').value, english: $('#fEnglish').checked, page });
const needYoutube = () => (info.connected ? true : (toast('Connect YouTube in Settings first (search uses your channel login)', true), false));
$('#btnCc').onclick = () => {
  const q = $('#ccQuery').value.trim();
  if (!q) return toast('Enter a topic', true);
  clipQuery = q;
  if (needYoutube()) task(`Searching Creative Commons videos: ${q}`, async () => {
    const r = await call('find_clips', { query: q, opts: searchOpts() });
    showClips(r.items, r.next || '');
  });
};
$('#btnMore').onclick = () => task('Loading 50 more videos…', async () => {
  const r = await call('find_clips', { query: clipQuery, opts: searchOpts(clipNext) });
  const seen = new Set(clipList.map((c) => c.id));
  clipList = clipList.concat(arr(r.items).filter((c) => !seen.has(c.id))); // appended, so selections keep their index
  clipNext = r.next || '';
  renderClips();
  updateClipSel();
  log(`Now ${clipList.length} videos`);
});
$('#btnCcChannel').onclick = () => {
  if (needYoutube()) task('Finding videos that fit your channel…', async () => {
    const r = await call('channel_clips');
    log(`Searched: ${arr(r.queries).join(' · ')}`);
    clipQuery = '';
    showClips(r.results);
  });
};
$('#btnTwitch').onclick = () => {
  const login = $('#twLogin').value.trim();
  if (!login) return toast('Enter a Twitch username', true);
  task(`Finding top Twitch clips for ${login}…`, async () => showClips(await call('twitch_clips', { login, days: +$('#twDays').value })));
};
$('#btnMakeClips').onclick = () => {
  const items = clipSrc === 'link' ? linkItems() : [...clipPicked].map((i) => ({ url: clipList[i].url, title: clipList[i].title, channel: clipList[i].channel }));
  if (!items.length) return toast(clipSrc === 'link' ? 'Paste at least one link' : 'Select at least one video', true);
  if (clipSrc !== 'youtube' && !$('#permOk').checked) return toast('Confirm you have permission to use these clips', true);
  task(`Making ${items.length} clip short(s)…`, async () => {
    const n = await call('make_clips', { items, tags: splitTags($('#clipTags').value), per: +$('#clipPer').value });
    toast(`${n}/${items.length} clips ready. Review them in the Library before posting.`);
  });
};

/* Long video / stream VOD: rights first, then Find clips ranks the moments (no AI), you nudge and hear them, then
   Make selected cuts only those. The clips are for the channel picked in the sidebar. */
const clock = (t) => ((t = Math.round(t)) >= 3600 ? `${Math.floor(t / 3600)}:${String(Math.floor(t / 60) % 60).padStart(2, '0')}:${String(t % 60).padStart(2, '0')}` : mmss(t));
const vodRight = () => ($('input[name="vodRight"]:checked') || {}).value || '';
const GOOD_EVIDENCE = new Set(['clear hook', 'payoff', 'strong reaction', 'HUD confirmed', 'chat spike', 'fits your niche', 'room for narration', 'most replayed', 'comments point here', 'chat hype', 'laughter', 'setup → payoff']);
const PLAY_ICON = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 5l12 7-12 7z"/></svg>', STOP_ICON = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 7h10v10H7z"/></svg>';
let vodKind = 'file', vodAudio = null;
function vodForm() {
  $$('#vodKind button').forEach((b) => (b.classList.toggle('active', b.dataset.kind === vodKind), b.setAttribute('aria-pressed', b.dataset.kind === vodKind)));
  $('#vodDrop').classList.toggle('hidden', vodKind !== 'file');
  $('#vodUrl').classList.toggle('hidden', vodKind !== 'url');
  $('#vodMany').classList.toggle('hidden', vodKind !== 'many');
  // Several videos: the reason is the default for every row; "who authorized it" is asked in each authorized row.
  $('#vodWho').classList.toggle('hidden', vodRight() !== 'authorized' || vodKind === 'many');
  setText($('#btnVod'), vodKind === 'many' ? 'Find clips in all' : 'Find clips');
  if (vodKind === 'many') renderStage();
  $('#vodCornerBox').classList.toggle('hidden', $('#vodLayout').value !== 'split');
  const long = $('#vodLong').checked;
  $('#vodLength option[value="60-90"]').disabled = !long;
  if (!long && $('#vodLength').value === '60-90') $('#vodLength').value = '30-45';
  setText($('#vodFor'), vodForText());
}
function vodForText() {
  const ch = [...$('#chanSel').options].find((o) => o.value && o.value === settings.active_channel);
  return ch ? `Clips for ${ch.textContent}` : 'Clips for the channel picked in the sidebar';
}
$$('#vodKind button').forEach((b) => (b.onclick = () => ((vodKind = b.dataset.kind), vodForm())));
$$('input[name="vodRight"]').forEach((r) => (r.onchange = vodForm));
['#vodLayout', '#vodLong'].forEach((s) => $(s).addEventListener('change', vodForm));
const vodOpts = () => ({ count: +$('#vodCount').value, length: $('#vodLength').value, layout: $('#vodLayout').value, facecam: $('#vodLayout').value === 'split' ? $('#vodCorner').value : null, profile: null, ...($('#vodStyle').value ? { style: $('#vodStyle').value } : {}) });
// A file dropped on the window while the long-video form is open: its path (the computer doing the work must have it).
// Several files dropped at once (or any drop in Several videos) are added to the list instead.
tauriListen('tauri://drag-drop', (e) => {
  const ps = arr(e.payload && e.payload.paths).filter(Boolean);
  if (!ps.length || clipSrc !== 'vod') return;
  if (ps.length > 1 || vodKind === 'many') {
    if (vodKind !== 'many' && $('#vodPath').value.trim()) ps.unshift($('#vodPath').value.trim());
    vodKind = 'many';
    const have = stageLines();
    $('#vodLinks').value = [...have, ...ps.filter((p) => !have.includes(p))].join('\n');
  } else {
    vodKind = 'file';
    $('#vodPath').value = ps[0];
  }
  vodForm();
});
tauriListen('tauri://drag-enter', () => clipSrc === 'vod' && $(vodKind === 'many' ? '#vodMany' : '#vodDrop').classList.add('over'));
['tauri://drag-leave', 'tauri://drag-drop'].forEach((n) => tauriListen(n, () => ['#vodDrop', '#vodMany'].forEach((s) => $(s).classList.remove('over'))));
function stopVodAudio() {
  if (vodAudio) vodAudio.pause();
  vodAudio = null;
  $$('[data-vplay][aria-pressed="true"]').forEach((b) => ((b.innerHTML = `${PLAY_ICON}<span>Play 10 s</span>`), b.setAttribute('aria-pressed', 'false')));
}
const nudges = (i, edge) => `<span class="seg small" role="group" aria-label="Move the ${edge}">${[-5, -1, 1, 5].map((d) => `<button data-nudge="${i}:${edge}:${d}" aria-label="${edge === 'start' ? 'Start' : 'End'} ${Math.abs(d)} s ${d < 0 ? 'earlier' : 'later'}">${d < 0 ? '−' : '+'}${Math.abs(d)}</button>`).join('')}</span>`;
function renderVod() {
  $('#vodBox').classList.toggle('hidden', clipSrc !== 'vod' || !vod);
  if (!vod) return;
  const list = arr(vod.candidates), src = vod.source || {};
  setText($('#vodTitle'), (src.pathOrUrl || '').split(/[\\/]/).pop().replace(/\.[^.]+$/, '') || 'Long video');
  setText($('#vodInfo'), `${clock(vod.duration || 0)} · ${src.kind === 'url' ? 'YouTube link' : 'video file'} · ${({ own: 'your own', ccby: 'Creative Commons (CC BY)', authorized: `authorized by ${src.authorizedBy || 'the creator'}` })[src.rights] || ''}`);
  setHTML($('#vodNotes'), arr(vod.notes).map((n) => `<li>${esc(n)}</li>`).join(''));
  vodSelected();
  const ed = isEditorial(vod);
  $('#btnVodExport').classList.toggle('hidden', !ed);
  $('#vodExportRow').classList.toggle('hidden', !ed);
  if (ed && !$('#vodFolder').value && vod.folder) $('#vodFolder').value = vod.folder;
  // Keyed by moment: a nudge redraws only its own row; the rest keep their ticks, focus and any player. An open editor
  // is its own item under its row, drawn once when opened (its fields then change in place).
  const items = [];
  for (const i of shownPicks(vod)) {
    items.push([`${vod.id}:${i}`, vodRow(list[i], i)]);
    if (vod.ed && vod.ed.i === i) items.push([`${vod.id}:${i}:ed`, vod.ed.html]);
  }
  patchList($('#vodList'), items, '<li class="empty">No clips worth making in this video. The notes above say why.</li>');
}
function vodSelected() {
  setText($('#vodSel'), `${vod.picked.size} selected`);
  $('#btnVodMake').disabled = !vod.picked.size;
  $('#btnVodExport').disabled = !vod.picked.size;
}
// One moment of a report `g` (the single video, or one video of the queue: {id, candidates, picked}).
const vodRow = (c, i, g = vod) => `<li class="vc-row${c.blocked ? ' is-blocked' : ''}${c.editorial ? ' is-ed' : ''}">
        <input type="checkbox" data-vpick="${i}" ${g.picked.has(i) ? 'checked' : ''} ${c.blocked ? 'disabled' : ''} aria-label="${c.editorial ? 'Select' : 'Make a clip from'} ${clock(c.start)}">
        ${c.editorial ? `<div class="vc-fit" title="Editorial score out of 100: first-second hook, standalone clarity, payoff and crop/caption readability. A judgement of the edit, not a probability of going viral."><b>${Math.round(((rescoreOf(g, i) || {}).rescored && rescoreOf(g, i).editorial || c.editorial).total || 0)}</b><small>editorial score</small></div>`
          : `<div class="vc-fit" title="Fit score: how well this works as a short for this channel, not a prediction of views"><b>${Math.round(c.fitScore || 0)}</b><small>fit</small></div>`}
        <div class="vc-body">
          <div class="vc-times"><span class="vc-t"><small>Start</small><time>${clock(c.start)}</time>${c.blocked ? '' : nudges(i, 'start')}</span>
            <span class="vc-t"><small>End</small><time>${clock(c.end)}</time>${c.blocked ? '' : nudges(i, 'end')}</span><span class="vc-len">${Math.round(c.end - c.start)} s</span></div>
          <div class="vc-tags">${c.blocked ? '<span class="vc-tag bad">blocked</span>' : ''}${arr(c.evidence).map((e) => `<span class="vc-tag${GOOD_EVIDENCE.has(e) ? ' good' : ''}">${esc(e)}</span>`).join('')}${arr(c.flags).map((f) => `<span class="vc-tag ${/already used/.test(f) ? 'bad' : 'warn'}">${esc(f)}</span>`).join('')}</div>
          ${c.editorial ? edDetails(c, i, g) : ''}
          ${arr(c.reasons).length ? `<p class="vc-why">${arr(c.reasons).map(esc).join(' · ')}</p>` : ''}
          <p class="vc-plan">${esc(c.cutPlan)}${arr(c.commentaryPlan).length ? ` · ${arr(c.commentaryPlan).length} narration spot${arr(c.commentaryPlan).length > 1 ? 's' : ''}` : ''}</p>
        </div>
        <div class="vc-acts"><button class="vc-play" data-vplay="${i}" aria-label="Play 10 s from ${clock(c.start)}">${PLAY_ICON}<span>Play 10 s</span></button>
        ${c.editorial && g === vod && !c.blocked ? `<button data-vedit="${i}" aria-expanded="${!!(vod.ed && vod.ed.i === i)}" aria-controls="vcEd-${i}">${vod.drafts && vod.drafts[i] ? 'Edit draft' : 'Edit'}</button>` : ''}</div></li>`;
let vodTrims = Promise.resolve(); // nudges run one after another, each from the last saved times
/** Ticks, nudges and Play in a results list. `cur()` is that list's report now ({id, candidates, picked}); `picked()`
    after a tick, `redraw()` after a nudge. */
async function vcClick(e, cur, picked, redraw) {
  const g = cur();
  if (!g) return;
  const box = e.target.closest('[data-vpick]'), play = e.target.closest('[data-vplay]'), nudge = e.target.closest('[data-nudge]');
  if (box) {
    const i = +box.dataset.vpick;
    box.checked ? g.picked.add(i) : g.picked.delete(i);
    box.closest('li')._h = vodRow(g.candidates[i], i, g); // the row now matches its markup again: no redraw needed
    picked();
  }
  if (nudge) {
    const [i, edge, d] = nudge.dataset.nudge.split(':'), id = g.id;
    vodTrims = vodTrims.then(async () => {
      if (cur() !== g) return; // another video was analysed meanwhile
      const c = g.candidates[+i], start = c.start + (edge === 'start' ? +d : 0), end = c.end + (edge === 'end' ? +d : 0);
      try {
        const r = await call('vod_trim', { reportId: id, index: +i, start, end }, { quiet: true });
        if (cur() === g) (g.candidates[+i] = r), redraw(+i);
      } catch (err) {
        toast(`Can't move it: ${err}`, true);
      }
    });
  }
  if (!play) return;
  const key = `${g.id}:${play.dataset.vplay}`, c = arr(g.candidates)[+play.dataset.vplay], again = vodAudio && vodAudio.dataset.i === key;
  stopVodAudio();
  if (again || !c) return;
  try {
    const path = await call('vod_preview', { reportId: g.id, at: c.start }, { quiet: true });
    vodAudio = new Audio(convertFileSrc(path));
    vodAudio.dataset.i = key;
    vodAudio.onended = stopVodAudio;
    play.innerHTML = `${STOP_ICON}<span>Stop</span>`;
    play.setAttribute('aria-pressed', 'true');
    // A webview that blocks playback after the wait shows a player to press instead.
    await vodAudio.play().catch(() => {
      vodAudio.controls = true;
      play.closest('.vc-row').querySelector('.vc-body').append(vodAudio);
    });
  } catch (err) {
    stopVodAudio();
    toast(`Can't play this moment: ${err}`, true);
  }
}
$('#vodList').onclick = (e) => {
  const ed = e.target.closest('[data-vedit]');
  if (ed) return toggleEditor(+ed.dataset.vedit);
  if (e.target.closest('.vc-edit')) return edClick(e);
  vcClick(e, () => vod, vodSelected, (i) => (trimmed(i), renderVod()));
};
$('#btnVod').onclick = () => {
  if (vodKind === 'many') return vqFindAll();
  const rights = vodRight(), path = (vodKind === 'file' ? $('#vodPath') : $('#vodUrl')).value.trim(), who = $('#vodWho').value.trim();
  if (!path) return toast(vodKind === 'file' ? 'Drop the video file or paste its path' : 'Paste the YouTube link', true);
  if (!rights) return toast('Choose why you may clip this video', true);
  if (rights === 'authorized' && vodKind !== 'file') return toast("A link can't authorize downloading someone else's video: add the file the creator gave you", true);
  if (rights === 'ccby' && vodKind !== 'url') return toast('Creative Commons needs the YouTube link, so the licence can be checked and credited', true);
  if (rights === 'authorized' && who.length < 3) return toast('Say who authorized it and how', true);
  if (!settings.active_channel) return toast('Link a YouTube channel first: the clips are made for it', true);
  const source = { kind: vodKind, pathOrUrl: path, rights, authorizedBy: rights === 'authorized' ? who : null, channelId: settings.active_channel };
  stopVodAudio();
  task('Finding clips in the long video…', async () => {
    const r = await call('vod_analyze', { source, opts: vodOpts() });
    vod = { ...r, picked: new Set(arr(r.candidates).map((c, i) => (c.blocked ? -1 : i)).filter((i) => i >= 0)), drafts: {}, ed: null };
    if (isEditorial(vod)) vod.picked = new Set(shownPicks(vod).filter((i) => !vod.candidates[i].blocked));
    vod.orig = arr(vod.candidates).map((c) => [c.start, c.end]);
    vod.rescore = {};
    renderVod();
    await loadDrafts(vod);
  });
};
$('#btnVodMake').onclick = () => {
  if (!vod || !vod.picked.size) return toast('Tick at least one moment', true);
  const picks = [...vod.picked].sort((a, b) => a - b);
  stopVodAudio();
  task(`Making ${picks.length} clip(s) from the long video…`, async () => {
    toast('Each clip shows in the Library as it is made; progress is in the activity window (bottom right).');
    const n = await call('vod_make', { reportId: vod.id, picks, opts: vodOpts() });
    toast(`${n}/${picks.length} clips ready. Review them in the Library before posting.`);
  });
};

/* Review before rendering (editorial picks). Up to 10 ranked picks, each with its editorial score and breakdown, the chat,
   audio and visual evidence on their own rows, confidence, missing signals and source timestamps. Edit opens one pick's
   draft under its row: opening shot (time, length, teaser, a frame to open on), trim, layout, captions, an optional
   analysis, and a preview with the platform UI zones. Every change is checked and saved by vod_draft_set; Export
   selected drafts renders only the ticked ones into a folder. Nothing here uploads. */
const ED_MAX = 10;
const BREAKDOWN = [['hook', 'Hook', 30], ['clarity', 'Clarity', 25], ['payoff', 'Payoff', 30], ['readability', 'Readability', 15]];
const isEditorial = (g) => !!g && arr(g.candidates).some((c) => c && c.editorial);
// The picks shown: an editorial report's best ten by editorial score (fewer when there are fewer; never padded), else all.
const shownPicks = (g) => {
  const idx = arr(g.candidates).map((_, i) => i);
  if (!isEditorial(g)) return idx;
  const total = (i) => (g.candidates[i].editorial || {}).total || 0;
  return idx.filter((i) => g.candidates[i].editorial).sort((a, b) => total(b) - total(a) || a - b).slice(0, ED_MAX);
};
// "1:02:03.4" / "62.4" / "1:02" -> seconds (NaN when unreadable); and back, to a tenth of a second.
const parseT = (v) => {
  const p = String(v).trim().split(':');
  if (!p[0] || p.length > 3 || p.some((x) => !/^\d+(\.\d+)?$/.test(x.trim()))) return NaN;
  return p.reduce((t, x) => t * 60 + +x, 0);
};
const fmtT = (t) => {
  const d = Math.round(t * 10) / 10, s = Math.floor(d), f = Math.round((d - s) * 10);
  return `${clock(s)}.${f}`;
};
// One signal for its evidence row: what was measured, or "missing".
function sigText(kind, x) {
  if (!x || x.present === false) return '';
  const n = (v) => (typeof v === 'number' ? String(Math.round(v * 100) / 100) : String(v));
  const parts = [];
  if (kind === 'chat') {
    if (x.count10s != null) parts.push(`${n(x.count10s)} messages in 10 s${x.baseline != null ? ` (usually ${n(x.baseline)})` : ''}`);
    if (x.uniqueChatters != null) parts.push(`${n(x.uniqueChatters)} chatters`);
    if (x.offsetUsed != null) parts.push(`offset ${x.offsetUsed >= 0 ? '+' : ''}${n(x.offsetUsed)} s`);
  } else {
    for (const [k, v] of Object.entries(x)) if (!['present', 'note'].includes(k) && ['number', 'string', 'boolean'].includes(typeof v) && parts.length < 4) parts.push(`${k} ${n(v)}`);
  }
  if (x.note) parts.push(x.note);
  return parts.join(' · ') || 'present';
}
// The re-score of a pick you trimmed, when its range differs from the analysed one (else null).
const rescoreOf = (g, i) => {
  const r = g && g.rescore && g.rescore[i], o = g && g.orig && g.orig[i];
  return r && o && (Math.abs(r.a - o[0]) > 0.05 || Math.abs(r.b - o[1]) > 0.05) ? r : null;
};
const edDetails = (c, i, g) => {
  const rs = rescoreOf(g, i);
  const e = (rs && rs.rescored && rs.editorial) || c.editorial || {}, sig = c.signals || {}, b = c.beats || {}, fs = c.firstShot;
  const rows = [['chat', 'Chat'], ['audio', 'Audio'], ['visual', 'Visual'], ['transcript', 'Transcript']].filter(([k]) => k !== 'transcript' || sig.transcript)
    .map(([k, label]) => { const t = sigText(k, sig[k]); return `<div class="vc-ev-row${t ? '' : ' is-missing'}"><dt>${label}</dt><dd>${t ? esc(t) : 'missing'}</dd></div>`; }).join('');
  const conf = ['high', 'medium', 'low'].includes(c.confidence) ? c.confidence : '';
  const beats = [['setup', 'Setup'], ['reveal', 'Reveal'], ['reaction', 'Reaction']].filter(([k]) => Number.isFinite(b[k])).map(([k, l]) => `${l} <time>${clock(b[k])}</time>`);
  if (fs && Number.isFinite(fs.at)) beats.push(`Opens on <time>${clock(fs.at)}</time>${fs.kind ? ` (${esc(fs.kind)})` : ''}`);
  return `${rs ? `<div class="vc-tags vc-cuts">${rs.rescored ? '<span class="vc-tag good">re-scored</span>' : '<span class="vc-tag warn" title="The score is still the analysed range\'s: this build cannot score an edited range yet">not re-scored</span>'}${arr(rs.warnings).map((w) => `<span class="vc-tag bad">${esc(w)}</span>`).join('')}</div>` : ''}
    <dl class="vc-score" aria-label="Editorial score breakdown">${BREAKDOWN.map(([k, l, max]) => { const v = Math.max(0, Math.min(max, Math.round(e[k] || 0)));
      return `<div><dt>${l}</dt><dd><span class="vc-bar" aria-hidden="true"><i style="width:${Math.round((v / max) * 100)}%"></i></span>${v}/${max}</dd></div>`; }).join('')}</dl>
    <dl class="vc-ev" aria-label="Evidence">${rows}</dl>
    <div class="vc-tags">${conf ? `<span class="vc-tag conf-${conf}${conf === 'high' ? ' good' : conf === 'low' ? ' warn' : ''}">${conf} confidence</span>` : ''}${arr(c.missing).map((m) => `<span class="vc-tag warn">no ${esc(m)}</span>`).join('')}</div>
    ${beats.length ? `<p class="vc-plan vc-beats">Source: ${beats.join(' · ')}</p>` : ''}`;
};

async function loadDrafts(g) {
  try {
    const st = await call('vod_drafts_get', { reportId: g.id }, { quiet: true });
    if (vod !== g) return;
    Object.assign(g, { drafts: st.drafts || {}, safe: st.safe, writer: !!st.writer, folder: st.folder || '' });
    renderVod();
  } catch {}
}
// A pick's draft as the analysis suggests it (before you change anything): its times, opening shot and transcript lines.
function defaultDraft(c) {
  const a = c.start, b = c.end, fs = c.firstShot || {}, local = (vod.source || {}).kind === 'file';
  const useTeaser = local && fs.kind === 'teaser';
  let at = Number.isFinite(fs.at) && local ? fs.at : a;
  const len = Math.min(useTeaser ? 3 : 5, Math.max(0.5, Number.isFinite(fs.len) ? fs.len : 1.5));
  if (!useTeaser && (at < a || at + len > b)) at = a;
  // Auto-caption censor marks ("[ __ ]") are never shown as words; the line keeps the rest.
  const captions = arr(c.lines).filter((l) => l.t1 > a && l.t0 < b).map((l) => ({ t0: Math.max(l.t0, a), t1: Math.min(l.t1, b), text: uncensor(l.text), low: !!l.low, ...(l.conf != null ? { conf: l.conf } : {}) })).filter((l) => l.text);
  return { sourceIn: a, sourceOut: b, firstShot: { at, len }, useTeaser, layout: 'gameplay', captions, hook: '', analysis: '' };
}
const uncensor = (t) => String(t || '').replace(/\[(?:\s|\\h|h(?=_))*_+(?:\s|\\h|(?<=_)h)*\]/g, ' ').split(/\s+/).filter(Boolean).join(' ');
const draftOf = (i) => JSON.parse(JSON.stringify((vod.drafts || {})[i] || defaultDraft(vod.candidates[i])));
const hasFacecam = (c) => arr(c.layouts).includes('facecam') || arr(c.facecamBox).length === 4;

function toggleEditor(i) {
  const was = vod.ed && vod.ed.i;
  vod.ed = null;
  if (was !== i) openEditor(i);
  renderVod();
  edSync();
  const btn = $(`[data-vedit="${i}"]`);
  if (was === i) btn && btn.focus();
  else $('#vodList .vc-edit [data-ed="at"]')?.focus({ preventScroll: true });
}
function openEditor(i) {
  const c = vod.candidates[i], d = draftOf(i);
  vod.ed = { i, d, frames: [], html: edHTML(c, d, i), safe: false };
  call('vod_draft_frames', { reportId: vod.id, index: i }, { quiet: true })
    .then((f) => vod.ed && vod.ed.i === i && ((vod.ed.frames = arr(f)), drawFrames()))
    .catch((e) => vod.ed && vod.ed.i === i && setHTML($('#vcFrames'), `<p class="hint">${esc(String(e))}</p>`));
}
const capRow = (l, k) => `<tr class="${l.low ? 'is-low' : ''}" data-cap="${k}">
    <td><input data-c="t0" value="${fmtT(l.t0)}" aria-label="Line ${k + 1} from" inputmode="decimal" /></td>
    <td><input data-c="t1" value="${fmtT(l.t1)}" aria-label="Line ${k + 1} to" inputmode="decimal" /></td>
    <td><input data-c="text" value="${esc(l.text)}" maxlength="120" aria-label="Line ${k + 1} text${l.low ? ' (unclear: check it)' : ''}"${l.low ? ' aria-describedby="vcLowNote"' : ''} />${l.low ? '<span class="vc-tag warn" title="Whisper was unsure of this line: listen and correct it, or delete it">check</span>' : ''}</td>
    <td><button class="ghost small" data-ed-act="delcap" data-k="${k}" aria-label="Delete line ${k + 1}">✕</button></td></tr>`;
const capRows = (d) => d.captions.map((l, k) => [`${k}:${l.t0}:${l.t1}:${l.low}:${l.text}`, capRow(l, k)]);
function edHTML(c, d, i) {
  const face = hasFacecam(c);
  return `<li class="vc-edit" id="vcEd-${i}" role="region" aria-label="Draft for ${clock(c.start)}">
  <div class="vc-ed-main">
    <div class="vc-warn" data-ed-warn role="status" aria-live="polite" hidden></div>
    <fieldset><legend>Opening shot</legend>
      <div class="vc-ed-line"><label>At <input data-ed="at" value="${fmtT(d.firstShot.at)}" inputmode="decimal" /></label>
        <label>Length <input data-ed="len" type="number" min="0.5" max="5" step="0.1" value="${d.firstShot.len}" /> s</label>
        <label class="vc-sw"><span class="switch"><input type="checkbox" data-ed="teaser"${d.useTeaser ? ' checked' : ''} /><span></span></span>Use teaser</label></div>
      <p class="hint">Opens the short on this shot, then plays the clip. A teaser may come from outside the clip but never shows the punchline.</p>
      <div class="vc-frames" id="vcFrames" role="group" aria-label="Frames to open on"><p class="hint">Loading frames…</p></div>
      <div class="vc-ed-line vc-hookline"><label>Hook <input data-ed="hook" class="vc-hook" value="${esc(d.hook || '')}" maxlength="60" placeholder="Automatic, from the transcript" aria-describedby="vcHookNote" /></label>
        <span class="hint" id="vcHookNote">Up to 7 words, shown at the top for the first seconds.</span></div>
    </fieldset>
    <fieldset><legend>Trim</legend>
      <div class="vc-ed-line"><label>In <input data-ed="in" value="${fmtT(d.sourceIn)}" inputmode="decimal" /></label><label>Out <input data-ed="out" value="${fmtT(d.sourceOut)}" inputmode="decimal" /></label>
        <span class="muted small" data-ed-len>${Math.round(d.sourceOut - d.sourceIn)} s</span></div>
      <p class="hint">Type a time (1:02:03.5 or seconds) or use the ±1 / ±5 buttons on the row above.</p>
    </fieldset>
    <fieldset><legend>Layout</legend>
      <span class="seg" role="radiogroup" aria-label="Layout"><button role="radio" data-layout="gameplay" aria-checked="${d.layout !== 'facecam'}" class="${d.layout !== 'facecam' ? 'active' : ''}">Gameplay</button><button role="radio" data-layout="facecam" aria-checked="${d.layout === 'facecam'}" class="${d.layout === 'facecam' ? 'active' : ''}"${face ? '' : ' disabled title="No facecam was found in this moment"'}>Facecam + gameplay</button></span>
      ${face ? '' : '<p class="hint">No facecam was found in this moment, so it stays gameplay.</p>'}
    </fieldset>
    <fieldset><legend>Captions</legend>
      <table class="vc-caps"><thead><tr><th>From</th><th>To</th><th>Text</th><th><span class="sr">Delete</span></th></tr></thead><tbody id="vcCaps">${capRows(d).map((r) => r[1]).join('')}</tbody></table>
      <div class="vc-ed-line"><button class="small" data-ed-act="addcap">Add line</button><span class="hint" id="vcLowNote">Lines marked check were unclear to Whisper: correct them by ear or delete them. Nothing is filled in for you.</span></div>
    </fieldset>
    <fieldset><legend>Original analysis <span class="hint">optional</span></legend>
      <textarea data-ed="analysis" rows="2" maxlength="600" placeholder="Why this moment works, in your own words (leave empty for none)">${esc(d.analysis)}</textarea>
      ${vod.writer ? '<div class="vc-ed-line"><button class="small" data-ed-act="ai">Draft it with AI</button><span class="hint">You edit it before export.</span></div>' : '<p class="hint">No AI writer is set up: write it yourself, or leave it empty.</p>'}
    </fieldset>
  </div>
  <div class="vc-ed-side">
    <div class="vc-pv" data-pv="${d.layout}" aria-label="Preview of the short">
      <div class="vc-pv-pic"><img data-pv-img alt="" hidden /></div><div class="vc-pv-cam"><img data-pv-cam alt="" hidden /></div>
      <div class="vc-pv-hook">Hook</div><div class="vc-pv-cap" data-pv-cap>${esc((d.captions[0] || {}).text || 'Captions sit here')}</div>
      <div class="vc-safe" data-safe hidden><i class="z-top"></i><i class="z-right"></i><i class="z-bottom"></i></div>
    </div>
    <label class="vc-sw"><span class="switch"><input type="checkbox" data-ed="safe" /><span></span></span>Show platform UI zones</label>
    <p class="hint vc-pv-note">Shaded: Shorts / TikTok / Reels status bar, right rail and bottom bar. The hook and captions stay out of them.</p>
    <p class="vc-ed-status muted small" data-ed-status role="status" aria-live="polite">${(vod.drafts || {})[i] ? 'Saved' : 'Not saved yet'}</p>
    <div class="vc-ed-line"><button class="primary" data-ed-act="save">Save draft</button><button data-ed-act="close">Close</button></div>
  </div></li>`;
}
const c0 = (i) => vod.candidates[i] || {};
const edBox = () => vod && vod.ed && $(`#vcEd-${vod.ed.i}`);
function drawFrames() {
  const ed = vod.ed, box = $('#vcFrames');
  if (!ed || !box) return;
  if (!ed.frames.length) return setHTML(box, '<p class="hint">No frames could be read here.</p>');
  setHTML(box, ed.frames.map((f) => `<button class="vc-frame" data-frame="${f.t}" aria-pressed="false" aria-label="Open on ${fmtT(f.t)}${f.label ? ` (${esc(f.label)})` : ''}"><img src="${esc(convertFileSrc(f.path))}" alt="" loading="lazy" /><small>${fmtT(f.t)}${f.label ? ` · ${esc(f.label)}` : ''}</small></button>`).join(''));
  edSync();
}
// The editor's state shown in place (no redraw): frame pressed, preview picture, layout, safe zones, lengths.
function edSync() {
  const ed = vod.ed, box = edBox();
  if (!ed || !box) return;
  const d = ed.d, near = ed.frames.length ? ed.frames.reduce((a, f) => (Math.abs(f.t - d.firstShot.at) < Math.abs(a.t - d.firstShot.at) ? f : a)) : null;
  $$('[data-frame]', box).forEach((b) => setAttr(b, 'aria-pressed', String(near && +b.dataset.frame === near.t && Math.abs(near.t - d.firstShot.at) < 0.75)));
  for (const img of [$('[data-pv-img]', box), $('[data-pv-cam]', box)]) {
    const src = near ? convertFileSrc(near.path) : '';
    if (src && img.getAttribute('src') !== src) img.src = src;
    img.hidden = !src;
  }
  setAttr($('.vc-pv', box), 'data-pv', d.layout);
  $$('[data-layout]', box).forEach((b) => (b.classList.toggle('active', b.dataset.layout === d.layout), setAttr(b, 'aria-checked', String(b.dataset.layout === d.layout))));
  setText($('[data-ed-len]', box), `${Math.round(d.sourceOut - d.sourceIn)} s${Math.abs(d.firstShot.at - d.sourceIn) > 0.05 ? ` + ${d.firstShot.len} s opening` : ''}`);
  setText($('[data-pv-cap]', box), (d.captions[0] || {}).text || 'Captions sit here');
  setText($('.vc-pv-hook', box), d.hook || 'Hook');
  const rs = rescoreOf(vod, ed.i), warn = $('[data-ed-warn]', box), cuts = rs ? arr(rs.warnings) : [];
  warn.hidden = !cuts.length && !(rs && !rs.rescored);
  setHTML(warn, rs ? `${cuts.length ? `<b>This edit ${cuts.map(esc).join('; ')}.</b>` : ''} <span>${rs.rescored ? 'Score updated for the new range.' : `Score not re-scored: ${Math.round((c0(ed.i).editorial || {}).total || 0)} is still the analysed range's.`}</span>` : '');
  const safe = $('[data-safe]', box), z = vod.safe;
  safe.hidden = !ed.safe;
  const pct = (v, of) => `${((v / of) * 100).toFixed(2)}%`;
  if (z) {
    // The hook and captions where the render puts them: inside the same zones (from the app, not copied here).
    const hook = $('.vc-pv-hook', box), cap = $('[data-pv-cap]', box);
    if (hook.style.top !== pct(z.top + 20, z.h)) hook.style.top = pct(z.top + 20, z.h);
    if (cap.style.bottom !== pct(z.bottom, z.h)) Object.assign(cap.style, { bottom: pct(z.bottom, z.h), left: pct(z.right, z.w), right: pct(z.right, z.w) });
  }
  if (z && ed.safe) {
    $('.z-top', safe).style.height = pct(z.top, z.h);
    $('.z-bottom', safe).style.height = pct(z.bottom, z.h);
    Object.assign($('.z-right', safe).style, { width: pct(z.right, z.w), top: pct(z.top, z.h), bottom: pct(z.bottom, z.h) });
  }
}
// The fields read back into the draft (a field that does not read as a time keeps its last value and says so).
function edRead() {
  const ed = vod.ed, box = edBox(), d = ed.d, bad = [];
  const t = (sel, cur, what) => { const el = $(sel, box), v = parseT(el.value); if (Number.isNaN(v)) bad.push(what); return Number.isNaN(v) ? cur : v; };
  d.firstShot.at = t('[data-ed="at"]', d.firstShot.at, 'opening shot time');
  const len = +$('[data-ed="len"]', box).value;
  if (Number.isFinite(len) && len > 0) d.firstShot.len = len;
  d.useTeaser = $('[data-ed="teaser"]', box).checked;
  d.hook = $('[data-ed="hook"]', box).value.trim();
  d.analysis = $('[data-ed="analysis"]', box).value;
  d.captions = $$('#vcCaps tr', box).map((tr) => {
    const k = +tr.dataset.cap, old = d.captions[k] || {};
    return { t0: t(`[data-cap="${k}"] [data-c="t0"]`, old.t0, `line ${k + 1} start`), t1: t(`[data-cap="${k}"] [data-c="t1"]`, old.t1, `line ${k + 1} end`), text: $('[data-c="text"]', tr).value, low: !!old.low };
  });
  return bad;
}
let edSaving = Promise.resolve();
function edStatus(msg, err) {
  const el = $('[data-ed-status]', edBox() || document);
  if (!el) return;
  setText(el, msg);
  el.classList.toggle('err', !!err);
}
// Saves the draft (checked by the app); on success the fields show what was saved.
function edSave() {
  const ed = vod.ed;
  if (!ed) return edSaving;
  const bad = edRead();
  if (bad.length) {
    edStatus(`Not saved: ${bad.join(', ')} is not a time (use 1:02:03.5 or seconds)`, true);
    return edSaving;
  }
  const g = vod, i = ed.i, draft = JSON.parse(JSON.stringify(ed.d));
  edStatus('Saving…');
  edSaving = edSaving.then(async () => {
    try {
      const saved = await call('vod_draft_set', { reportId: g.id, index: i, draft }, { quiet: true });
      if (vod !== g) return;
      const first = !g.drafts[i], was = g.drafts[i];
      g.drafts[i] = saved;
      // Re-scored when the range differs from the last one scored (or analysed), or the opening shot moved.
      const last = g.rescore[i] || { a: g.orig[i][0], b: g.orig[i][1] };
      if (Math.abs(last.a - saved.sourceIn) > 0.001 || Math.abs(last.b - saved.sourceOut) > 0.001 || (was && moved(was, saved))) rescoreNow(g, i, saved);
      if (!g.ed || g.ed.i !== i) return;
      g.ed.d = JSON.parse(JSON.stringify(saved));
      edFill();
      edStatus('Saved');
      if (first) renderVod(); // the row's button now says Edit draft
    } catch (e) {
      edStatus(`Not saved: ${e}`, true);
    }
  });
  return edSaving;
}
// The draft's values into the fields (only those that differ; after a save, never the one being typed in).
function edFill(force) {
  const ed = vod.ed, box = edBox(), d = ed.d;
  if (!box) return;
  const put = (el, v) => el && (force || el !== document.activeElement) && el.value !== String(v) && (el.value = v);
  put($('[data-ed="at"]', box), fmtT(d.firstShot.at));
  put($('[data-ed="len"]', box), d.firstShot.len);
  put($('[data-ed="in"]', box), fmtT(d.sourceIn));
  put($('[data-ed="out"]', box), fmtT(d.sourceOut));
  $('[data-ed="teaser"]', box).checked = d.useTeaser;
  put($('[data-ed="hook"]', box), d.hook || '');
  patchList($('#vcCaps', box), capRows(d));
  edSync();
}
// After a trim: captions outside the new range are dropped or clipped to it (never invented), and an opening shot from
// inside the clip moves with it.
function fitDraft(d) {
  d.captions = d.captions.filter((l) => l.t1 > d.sourceIn && l.t0 < d.sourceOut).map((l) => ({ ...l, t0: Math.max(l.t0, d.sourceIn), t1: Math.min(l.t1, d.sourceOut) }));
  if (!d.useTeaser && (d.firstShot.at < d.sourceIn || d.firstShot.at + d.firstShot.len > d.sourceOut)) d.firstShot.at = d.sourceIn;
}
// A nudge on the row moved the pick: its draft (open or saved) follows.
function trimmed(i) {
  const c = vod.candidates[i], open = vod.ed && vod.ed.i === i;
  if (!open && !(vod.drafts || {})[i]) return rescoreNow(vod, i, { sourceIn: c.start, sourceOut: c.end });
  if (open) edRead();
  const d = open ? vod.ed.d : draftOf(i);
  (d.sourceIn = c.start), (d.sourceOut = c.end);
  fitDraft(d);
  if (open) return edFill(true), edSave();
  const g = vod;
  call('vod_draft_set', { reportId: g.id, index: i, draft: d }, { quiet: true }).then((s) => ((g.drafts[i] = s), rescoreNow(g, i, s))).catch((e) => toast(`Draft not updated: ${e}`, true));
}
// In/out or the opening shot changed between two drafts.
const moved = (a, b) => ['sourceIn', 'sourceOut'].some((k) => Math.abs(a[k] - b[k]) > 0.001) || Math.abs(a.firstShot.at - b.firstShot.at) > 0.001 || Math.abs(a.firstShot.len - b.firstShot.len) > 0.001 || !!a.useTeaser !== !!b.useTeaser;
// What the edited range cuts (a beat, the punchline, a hook/payoff line) and its score: on the row and in the editor.
async function rescoreNow(g, i, d) {
  const n = ((g.rsq ||= {})[i] = ((g.rsq || {})[i] || 0) + 1);
  try {
    const r = await call('vod_rescore', { reportId: g.id, index: i, sourceIn: d.sourceIn, sourceOut: d.sourceOut }, { quiet: true });
    if (vod !== g || g.rsq[i] !== n) return; // a later edit's answer wins
    g.rescore[i] = { ...r, a: d.sourceIn, b: d.sourceOut };
    renderVod();
    edSync();
  } catch {}
}
// Typed in/out: through the same trim as the nudges (kept near the moment, never over a menu screen), then saved.
async function edTrim() {
  const ed = vod.ed, box = edBox(), g = vod, i = ed.i;
  const a = parseT($('[data-ed="in"]', box).value), b = parseT($('[data-ed="out"]', box).value);
  if (Number.isNaN(a) || Number.isNaN(b)) return edStatus('Not saved: In and Out must be times (1:02:03.5 or seconds)', true);
  try {
    const r = await call('vod_trim', { reportId: g.id, index: i, start: a, end: b }, { quiet: true });
    if (vod !== g) return;
    g.candidates[i] = r;
    if (Math.abs(r.start - a) > 0.05 || Math.abs(r.end - b) > 0.05) toast(`Kept within the moment: ${clock(r.start)} – ${clock(r.end)}`);
    trimmed(i);
    renderVod();
  } catch (e) {
    edStatus(`Can't trim there: ${e}`, true);
    edFill();
  }
}
async function edClick(e) {
  const ed = vod.ed, box = edBox();
  if (!ed || !box) return;
  const t = e.target, act = t.closest('[data-ed-act]'), lay = t.closest('[data-layout]'), fr = t.closest('[data-frame]');
  if (lay && !lay.disabled) return edRead(), (ed.d.layout = lay.dataset.layout), edSync(), edSave();
  if (fr) {
    edRead();
    const at = +fr.dataset.frame;
    ed.d.firstShot.at = at;
    // A frame outside the clip can only be a teaser.
    if (at < ed.d.sourceIn || at + ed.d.firstShot.len > ed.d.sourceOut) (ed.d.useTeaser = true), (ed.d.firstShot.len = Math.min(ed.d.firstShot.len, 3));
    edFill(true);
    return edSave();
  }
  if (!act) return;
  const a = act.dataset.edAct;
  if (a === 'close') return toggleEditor(ed.i);
  if (a === 'save') return edSave();
  if (a === 'addcap') {
    edRead();
    const last = ed.d.captions[ed.d.captions.length - 1], t0 = last ? Math.min(last.t1, ed.d.sourceOut - 0.5) : ed.d.sourceIn;
    ed.d.captions.push({ t0, t1: Math.min(t0 + 2, ed.d.sourceOut), text: '', low: false });
    patchList($('#vcCaps', box), capRows(ed.d));
    return $('#vcCaps tr:last-child [data-c="text"]', box)?.focus();
  }
  if (a === 'delcap') {
    edRead();
    const k = +act.dataset.k;
    ed.d.captions.splice(k, 1);
    patchList($('#vcCaps', box), capRows(ed.d));
    ($(`#vcCaps [data-cap="${Math.min(k, ed.d.captions.length - 1)}"] [data-c="text"]`, box) || $('[data-ed-act="addcap"]', box)).focus();
    return edSave();
  }
  if (a === 'ai') {
    act.disabled = true;
    edStatus('The AI writer is drafting it…');
    try {
      await edSave();
      const text = await call('vod_draft_analysis', { reportId: vod.id, index: ed.i }, { quiet: true });
      const ta = $('[data-ed="analysis"]', box);
      if (ta && !ta.value.trim()) ta.value = text;
      else if (ta) ta.value = `${ta.value.trim()}\n${text}`;
      edSave();
    } catch (err) {
      edStatus(`No draft: ${err}`, true);
    } finally {
      act.disabled = false;
    }
  }
}
$('#vodList').addEventListener('change', (e) => {
  if (!vod || !vod.ed || !e.target.closest('.vc-edit')) return;
  const k = e.target.dataset.ed;
  if (k === 'safe') return (vod.ed.safe = e.target.checked), edSync();
  if (k === 'in' || k === 'out') return edTrim();
  if (k === 'teaser' && !e.target.checked) {
    edRead();
    fitDraft(vod.ed.d); // back inside the clip
    edFill(true);
  }
  edSave();
});
$('#vodList').addEventListener('keydown', (e) => {
  if (e.key !== 'Escape' || !vod || !vod.ed || !e.target.closest('.vc-edit')) return;
  e.preventDefault();
  toggleEditor(vod.ed.i);
});
$('#btnVodExport').onclick = () => {
  if (!vod || !vod.picked.size) return toast('Tick at least one draft', true);
  const g = vod, shown = new Set(shownPicks(g)), picks = [...g.picked].filter((i) => shown.has(i)).sort((a, b) => a - b);
  stopVodAudio();
  task(`Exporting ${picks.length} draft(s)…`, async () => {
    if (g.ed) await edSave();
    const ready = [];
    for (const i of picks) {
      if (g.drafts[i]) {
        ready.push(i);
        continue;
      }
      try {
        g.drafts[i] = await call('vod_draft_set', { reportId: g.id, index: i, draft: defaultDraft(g.candidates[i]) }, { quiet: true });
        ready.push(i);
      } catch (e) {
        toast(`${clock(g.candidates[i].start)}: open Edit first (${e})`, true);
      }
    }
    if (!ready.length) return;
    const r = (await call('vod_drafts_export', { reportId: g.id, picks: ready, folder: $('#vodFolder').value.trim() })) || {};
    const done = arr(r.exported).length;
    toast(`${done}/${picks.length} draft${picks.length > 1 ? 's' : ''} exported to ${r.folder || 'the folder'} (MP4 + .srt). Nothing was uploaded.`, done < picks.length);
    if (vod === g) renderVod();
  });
};

/* Several videos: a list to add (each with its reason, changeable per row), then the video queue. Its videos are looked
   at one after another in the background, each for the channel picked when it was added; each one's results open in its
   own group, and Make all selected makes the ticked moments of every video. Live updates only touch what changed. */
const RIGHTS = { own: 'My own', ccby: 'Creative Commons (CC BY)', authorized: 'Creator authorized' };
let stageRights = {}; // a row's own reason (and who authorized it), keyed by its line
const stageLines = () => [...new Set($('#vodLinks').value.split('\n').map((x) => x.trim()).filter(Boolean))];
const stageKind = (line) => (/^https?:\/\//i.test(line) ? 'url' : 'file');
const shortName = (line) => (stageKind(line) === 'url' ? line.replace(/^https?:\/\/(www\.)?/i, '') : line.split(/[\\/]/).pop());
const stageRow = (line, i) => {
  const r = (stageRights[line] || {}).rights || vodRight(), who = (stageRights[line] || {}).who || '', name = shortName(line);
  return `<li class="vq-srow"><span class="vc-tag">${stageKind(line) === 'url' ? 'Link' : 'File'}</span><span class="vq-sname" title="${esc(line)}">${esc(name)}</span>
    <select data-srights="${i}" aria-label="Why you may clip ${esc(name)}"><option value="" ${r ? '' : 'selected'} disabled>Why you may clip it…</option>${Object.entries(RIGHTS).map(([v, t]) => `<option value="${v}" ${r === v ? 'selected' : ''}>${t}</option>`).join('')}</select>
    <input data-swho="${i}" class="${r === 'authorized' ? '' : 'hidden'}" maxlength="200" value="${esc(who)}" placeholder="Who authorized it and how" aria-label="Who authorized ${esc(name)} and how">
    <button class="ghost small" data-srm="${i}" aria-label="Take ${esc(name)} off the list">✕</button></li>`;
};
function renderStage() {
  const lines = stageLines();
  patchList($('#vodStage'), lines.map((l, i) => [l, stageRow(l, i)]));
}
$('#vodLinks').addEventListener('input', renderStage);
$$('input[name="vodRight"]').forEach((r) => r.addEventListener('change', () => vodKind === 'many' && renderStage()));
$('#vodStage').addEventListener('change', (e) => {
  const sel = e.target.closest('[data-srights]');
  if (!sel) return;
  const line = stageLines()[+sel.dataset.srights];
  stageRights[line] = { ...stageRights[line], rights: sel.value };
  renderStage();
});
$('#vodStage').addEventListener('input', (e) => {
  const who = e.target.closest('[data-swho]');
  if (!who) return;
  const line = stageLines()[+who.dataset.swho], li = who.closest('li');
  stageRights[line] = { ...stageRights[line], rights: (stageRights[line] || {}).rights || vodRight(), who: who.value };
  li._h = stageRow(line, +who.dataset.swho); // typed: the row already shows it
});
$('#vodStage').addEventListener('click', (e) => {
  const rm = e.target.closest('[data-srm]');
  if (!rm) return;
  const lines = stageLines(), i = +rm.dataset.srm;
  delete stageRights[lines[i]];
  $('#vodLinks').value = lines.filter((_, k) => k !== i).join('\n');
  renderStage();
  ($(`[data-srm="${Math.min(i, lines.length - 2)}"]`) || $('#vodLinks')).focus();
});

let vq = [], vqReports = {}, vqNotes = {};
const chanName = (id) => ([...$('#chanSel').options].find((o) => o.value === id) || {}).textContent || 'another channel';
const VQ_STATE = { waiting: 'Waiting', running: 'Finding clips…', refused: 'Refused', failed: 'Failed', cancelled: 'Cancelled' };
async function vqLoadList() {
  try {
    vq = arr(await call('vod_queue_list', {}, { quiet: true }));
  } catch {}
  renderVq();
}
listen('vod-queue', (e) => {
  vq = arr(e.payload);
  renderVq();
});
listen('vod-queue-progress', (e) => {
  const p = e.payload || {};
  if (!p.id) return;
  vqNotes[p.id] = String(p.line || '').trim();
  setText($(`#vqList [data-vqnote="${CSS.escape(p.id)}"]`), vqNotes[p.id]);
});
function vqLoad(rid) {
  if (rid in vqReports) return;
  vqReports[rid] = null; // loading
  call('vod_report', { reportId: rid }, { quiet: true })
    .then((r) => ((vqReports[rid] = { ...r, picked: new Set(arr(r.candidates).map((c, i) => (c.blocked ? -1 : i)).filter((i) => i >= 0)) }), renderVq()))
    .catch(() => delete vqReports[rid]);
}
const vqItem = (it) => {
  const src = it.source || {}, o = it.opts || {}, done = it.status === 'done', open = it.status === 'waiting' || it.status === 'running';
  const what = `${src.kind === 'url' ? 'Link' : 'File'} · ${RIGHTS[src.rights] || 'no reason'} · Clips for ${esc(chanName(src.channelId))} · ${o.count ? `${o.count} clip${o.count > 1 ? 's' : ''}` : 'Auto'}, ${esc(o.length || '30-45')} s`;
  const state = done ? `${it.found} clip${it.found === 1 ? '' : 's'} worth making` : VQ_STATE[it.status] || it.status;
  return `<li class="vq-item is-${esc(it.status)}" data-vqid="${esc(it.id)}">
    <div class="vq-head"><span class="vq-dot" aria-hidden="true"></span>
      <div class="vq-name"><b title="${esc(src.pathOrUrl)}">${esc(it.title || src.pathOrUrl)}</b><small>${what}</small></div>
      <span class="vq-state">${esc(state)}</span>
      ${open ? `<button class="ghost small" data-vqcancel="${esc(it.id)}" aria-label="Cancel ${esc(it.title)}">Cancel</button>` : `<button class="ghost small" data-vqrm="${esc(it.id)}" aria-label="Take ${esc(it.title)} off the queue">Remove</button>`}</div>
    <p class="vq-note${it.status === 'refused' || it.status === 'failed' ? ' bad' : ''}" data-vqnote="${esc(it.id)}"></p>
    ${done && it.found ? `<details class="vq-res" data-rid="${esc(it.reportId)}"><summary>Clips from this video <span class="muted" data-vqsel></span></summary><ul class="vc-notes"></ul><ol class="vc-list"></ol></details>` : ''}</li>`;
};
function vqPicked() {
  const n = vq.reduce((a, it) => a + (it.status === 'done' && vqReports[it.reportId] ? vqReports[it.reportId].picked.size : 0), 0);
  setText($('#vqSel'), `${n} selected`);
  $('#btnVqMake').disabled = !n;
  $$('#vqList details[data-rid]').forEach((d) => {
    const g = vqReports[d.dataset.rid];
    setText($('[data-vqsel]', d), g ? `· ${g.picked.size} of ${arr(g.candidates).length} ticked` : '· loading…');
  });
}
function renderVq() {
  $('#vqBox').classList.toggle('hidden', clipSrc !== 'vod' || !vq.length);
  if (clipSrc !== 'vod' || !vq.length) return;
  const count = (s) => vq.filter((it) => it.status === s).length, parts = [];
  for (const [s, t] of [['running', 'running'], ['waiting', 'waiting'], ['done', 'done'], ['refused', 'refused'], ['failed', 'failed'], ['cancelled', 'cancelled']]) if (count(s)) parts.push(`${count(s)} ${t}`);
  setText($('#vqInfo'), `${vq.length} video${vq.length === 1 ? '' : 's'}: ${parts.join(' · ')}`);
  patchList($('#vqList'), vq.map((it) => [it.id, vqItem(it)]));
  for (const it of vq) {
    const note = $(`#vqList [data-vqnote="${CSS.escape(it.id)}"]`);
    setText(note, it.status === 'running' ? vqNotes[it.id] || 'Waiting its turn in the queue…' : it.status === 'waiting' ? '' : it.error || '');
    if (it.status !== 'done' || !it.found) continue;
    vqLoad(it.reportId);
    const g = vqReports[it.reportId], d = $(`#vqList details[data-rid="${CSS.escape(it.reportId)}"]`);
    if (!g || !d) continue;
    setHTML($('.vc-notes', d), arr(g.notes).map((n) => `<li>${esc(n)}</li>`).join(''));
    patchList($('.vc-list', d), arr(g.candidates).map((c, i) => [`${g.id}:${i}`, vodRow(c, i, g)]), '<li class="empty">No clips worth making in this video.</li>');
  }
  vqPicked();
}
$('#vqList').onclick = (e) => {
  const cancel = e.target.closest('[data-vqcancel]'), rm = e.target.closest('[data-vqrm]'), d = e.target.closest('details[data-rid]');
  if (cancel) return call('vod_queue_cancel', { id: cancel.dataset.vqcancel }).then((s) => toast(s === 'running' ? 'Stopping it at its next step' : 'Cancelled'));
  if (rm) {
    const li = rm.closest('li'), next = li.nextElementSibling || li.previousElementSibling;
    return call('vod_queue_remove', { id: rm.dataset.vqrm }).then(() => next && $('button', next) && $('button', next).focus());
  }
  if (d) vcClick(e, () => vqReports[d.dataset.rid], vqPicked, renderVq);
};
$('#btnVqClear').onclick = () => call('vod_queue_remove', { id: null });
async function vqFindAll() {
  const lines = stageLines();
  if (!settings.active_channel) return toast('Link a YouTube channel first: the clips are made for it', true);
  const items = [];
  for (const line of lines) {
    const own = stageRights[line] || {}, rights = own.rights || vodRight();
    if (!rights) return toast(`Choose why you may clip ${shortName(line)}`, true);
    items.push({ source: { kind: stageKind(line), pathOrUrl: line, rights, authorizedBy: rights === 'authorized' ? (own.who || '').trim() : null, channelId: settings.active_channel }, opts: vodOpts() });
  }
  if (!items.length && !vq.some((it) => it.status === 'waiting')) return toast('Paste the links or drop the video files, one per line', true);
  const btn = $('#btnVod');
  btn.disabled = true;
  try {
    if (items.length) {
      const added = arr(await call('vod_queue_add', { items, start: true }));
      const refused = added.filter((it) => it.status === 'refused').length;
      $('#vodLinks').value = '';
      stageRights = {};
      renderStage();
      toast(`${added.length - refused} video${added.length - refused === 1 ? '' : 's'} queued${refused ? `; ${refused} refused (the queue says why)` : ''}. Clips are found one video after another in the background.`, refused > 0 && refused === added.length);
    } else await call('vod_queue_start');
    await vqLoadList();
  } catch {
  } finally {
    btn.disabled = false;
  }
}
$('#btnVqMake').onclick = () => {
  const batches = vq.filter((it) => it.status === 'done' && vqReports[it.reportId] && vqReports[it.reportId].picked.size)
    .map((it) => ({ reportId: it.reportId, picks: [...vqReports[it.reportId].picked].sort((a, b) => a - b), opts: it.opts }));
  const n = batches.reduce((a, b) => a + b.picks.length, 0);
  if (!n) return toast('Tick at least one moment', true);
  stopVodAudio();
  task(`Making ${n} clip(s) from ${batches.length} video(s)…`, async () => {
    toast('Each clip shows in the Library as it is made, for the channel its video was queued for.');
    const r = (await call('vod_make_many', { batches })) || {};
    const bad = arr(r.failed);
    toast(`${r.made || 0}/${r.queued || 0} clips ready. Review them in the Library before posting.${bad.length ? ` ${bad.length} video(s) could not be made: ${bad.map((b) => b.error).join('; ')}` : ''}`, bad.length > 0);
  });
};

/* ---------- rebrand ---------- */
// Standalone access uses the same locked review as the conversion wizard.
const bcOpen = document.createElement('button');
bcOpen.textContent = 'Create and review two brand concepts';
$('#btnRebrand').insertAdjacentElement('afterend', bcOpen);
bcOpen.onclick = () => {
  const channelId = settings.active_channel;
  if (!channelId) return toast('Select a connected channel first', true);
  const el = $('#rbResult');
  BrandConvert.mountConcepts(el, {channelId, direction: {genre: $('#rbNiche').value.trim() || 'Original analysis', format: 'Faceless breakdown', notes: ''},
    onPick: conceptId => BrandConvert.mountReview(el, {channelId, conceptId})});
};

let brand = null;
const hexOr = (c, d) => (/^#[0-9a-fA-F]{6}$/.test(c || '') ? c : d);
const fresh = (url) => `${url}${url.includes('?') ? '&' : '?'}v=${Date.now()}`; // a new address, so a re-rendered file is not shown from the cache
const artSrc = (p) => fresh(convertFileSrc(p));
/** Copies the PC's files to this Mac's Downloads/AIYT Studio (screen mode only; here they are on this computer already). */
async function saveToMac(files) {
  let last = '';
  for (const [path, name] of files) last = await tauriInvoke('remote_download', { host: REMOTE.host, token: sessionToken(), path, name });
  toast(`Saved to this Mac: ${last.replace(/\/[^/]*$/, '')}`);
}
$('#btnRebrand').onclick = () => {
  const niche = $('#rbNiche').value.trim();
  if (!niche) return toast('Enter the niche you want to win', true);
  task(`Designing a channel for “${niche}”…`, async () => {
    brand = await call('rebrand', { niche, writer: $('#wzWriter').value, imageModel: $('#wzImage').value, pending: false });
    renderBrand();
  });
};
function renderBrand() {
  $('#wzLink').classList.toggle('hidden', !brand.pending);
  const b = brand, st = b.style || {};
  const artName = (kind, p) => `${(arr(b.names)[0] || 'channel').slice(0, 60)} ${kind}.${String(p).split('.').pop()}`;
  setTimeout(() => $('#rbSave') && ($('#rbSave').onclick = () => task('Saving the channel art to this Mac…', () => saveToMac([[brand.banner, artName('banner', brand.banner)], [brand.avatar, artName('profile picture', brand.avatar)]]))));
  $('#rbResult').innerHTML = `
    <div class="card"><h3>Channel art</h3>
      <div class="brand-art"><img class="banner" id="rbBanner" src="${esc(artSrc(b.banner))}" alt="Banner"><img class="avatar" id="rbAvatar" src="${esc(artSrc(b.avatar))}" alt="Profile picture"></div>
      ${REMOTE && !fallback ? '<div class="row" style="margin:8px 0"><button class="small" id="rbSave">⬇ Save to this Mac</button></div>' : ''}
      <div class="grid4">
        <div><label class="lbl">Name</label><select id="rbName">${arr(b.names).map((n) => `<option>${esc(n)}</option>`).join('')}</select></div>
        <div><label class="lbl">Tagline</label><input id="rbTagline" value="${esc(b.tagline)}"></div>
        <div><label class="lbl">Colours</label><div class="row"><input type="color" id="rbC0" value="${hexOr(st.primary, '#ff2d55')}"><input type="color" id="rbC1" value="${hexOr(st.secondary, '#7c3aed')}"></div></div>
        <div><label class="lbl">Initials</label><input id="rbInit" maxlength="3" value="${esc(b.initials)}"></div>
      </div>
      <p class="note">${esc(st.vibe)}</p>
      <p class="note" id="rbArtNote">${artNote(b.art)}</p>
      <div class="card" style="margin:12px 0 0"><h3>Finish in YouTube Studio <span class="hint">YouTube only lets you change these yourself</span></h3>
        <ol class="steps">
          <li><b>Name:</b> ${arr(b.names).slice(0, 3).map((n) => `<span class="chip" data-copy="${esc(n)}" title="Copy">${esc(n)}</span>`).join('')}
            <a data-link="https://studio.youtube.com/channel/${esc(settings.active_channel)}/editing/details">open Basic info</a></li>
          <li><b>Handle:</b> ${arr(b.handles).map((h) => `<span class="chip" data-copy="${esc(String(h).replace(/^@?/, '@'))}" title="Copy">${esc(String(h).replace(/^@?/, '@'))}</span>`).join('') || '<span class="muted">pick one close to the name</span>'}
            <a data-link="https://studio.youtube.com/channel/${esc(settings.active_channel)}/editing/details">open Basic info</a></li>
          <li><b>Profile picture:</b> upload <code>avatar.png</code> from the art folder.
            <a data-link="https://studio.youtube.com/channel/${esc(settings.active_channel)}/editing/images">open Branding</a></li>
          <li><b>Banner, description, keywords, playlists:</b> the <b>Apply to my channel</b> button below does these for you.</li>
        </ol>
        <label class="row" style="margin-top:6px"><input type="checkbox" id="rbPlaylists" checked><span>Also create a playlist for each content pillar</span></label>
      </div>
      <div class="row end"><button class="ghost" id="rbFolder">Open art folder</button><button id="rbRedraw">Update text &amp; colours</button><button class="primary" id="rbAi">Regenerate AI art</button></div></div>
    <div class="card"><h3>Description &amp; keywords</h3>
      <textarea id="rbDesc" rows="7">${esc(b.description)}</textarea>
      <label class="lbl">Keywords <span class="hint">comma separated</span></label><textarea id="rbKw" rows="2">${esc(arr(b.keywords).join(', '))}</textarea>
      <label class="row" style="margin-top:12px"><input type="checkbox" id="rbBannerOk" checked><span>Also upload the banner</span></label>
      <p class="note">Apply changes your live channel's description, keywords and banner. Change the name and profile picture yourself in
        <a data-link="https://studio.youtube.com/">YouTube Studio</a> → Customization, because YouTube does not let apps change them. The profile picture is saved as avatar.png in the art folder.</p>
      <div class="row end"><button class="primary" id="rbApply">Apply to my channel</button></div></div>
    <div class="grid2">
      <div class="card"><h3>Content pillars</h3>${arr(b.pillars).map((p) => `<p><b>${esc(p.name)}</b><br><span class="muted">${esc(p.why)}</span></p><ul>${arr(p.examples).map((x) => `<li>${esc(x)}</li>`).join('')}</ul>`).join('')}</div>
      <div class="card"><h3>First videos</h3><div class="ideas">${arr(b.first_videos).map((x, i) => `<label><input type="checkbox" value="${i}" checked><span>${esc(x)}</span></label>`).join('')}</div>
        <p class="note">Posting plan: ${esc(b.schedule)}</p><div class="row end"><button class="primary" id="rbCreate">Create these shorts</button></div></div>
    </div>`;
  $('#rbFolder').onclick = () => call('open_job_folder', { id: '_brand' });
  $('#rbRedraw').onclick = async () => {
    await call('brand_art', { name: $('#rbName').value, tagline: $('#rbTagline').value, initials: $('#rbInit').value, primary: $('#rbC0').value, secondary: $('#rbC1').value, ai: false, niche: '', vibe: '', pending: !!b.pending });
    $('#rbBanner').src = artSrc(b.banner);
    $('#rbAvatar').src = artSrc(b.avatar);
  };
  $('#rbName').onchange = () => $('#rbRedraw').click();
  $('#rbAi').onclick = () => task('Designing channel art with AI…', async () => {
    const r = await call('brand_art', { name: $('#rbName').value, tagline: $('#rbTagline').value, initials: $('#rbInit').value, primary: $('#rbC0').value, secondary: $('#rbC1').value, ai: true, niche: $('#rbNiche').value, vibe: st.vibe || '', pending: !!b.pending });
    $('#rbBanner').src = artSrc(b.banner);
    $('#rbAvatar').src = artSrc(b.avatar);
    b.art = r;
    $('#rbArtNote').innerHTML = artNote(r);
  });
  $$('#rbResult [data-copy]').forEach((el) => (el.onclick = () => navigator.clipboard.writeText(el.dataset.copy).then(() => toast('Copied ' + el.dataset.copy))));
  $('#rbApply').onclick = async (e) => {
    const btn = e.currentTarget;
    if (!info.connected) return toast('Connect YouTube in Settings first', true);
    if (!btn.dataset.armed) {
      btn.dataset.armed = '1';
      btn.textContent = 'Click again to update your live channel';
      return setTimeout(() => { delete btn.dataset.armed; btn.textContent = 'Apply to my channel'; }, 5000);
    }
    btn.disabled = true;
    try {
      const msg = await call('apply_brand', { description: $('#rbDesc').value, keywords: splitTags($('#rbKw').value), banner: $('#rbBannerOk').checked,
        playlists: $('#rbPlaylists') && $('#rbPlaylists').checked ? arr(b.pillars) : [], about: `${$('#rbName').value}: ${$('#rbNiche').value}. ${b.tagline || ''} Pillars: ${arr(b.pillars).map((p) => p.name).join(', ')}` });
      settings = await call('get_settings');
      toast(`${msg}. Last step: set the name, handle and profile picture in YouTube Studio (see the checklist).`);
    } catch {}
    btn.disabled = false;
    delete btn.dataset.armed;
    btn.textContent = 'Apply to my channel';
  };
  $('#rbCreate').onclick = () => {
    const ideas = arr(b.first_videos), picked = $$('#rbResult .ideas input:checked').map((c) => ideas[c.value]);
    if (!picked.length) return toast('Select at least one idea', true);
    task(`Generating ${picked.length} short(s)…`, async () => {
      await call('generate', { topics: picked, tags: arr(b.keywords) });
      toast('Done. Open the Library to review.');
    });
  };
}

/* ---------- create: ideas for the signed-in channel ---------- */
$('#btnChannelIdeas').onclick = () => {
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  const count = Math.max(1, Math.min(20, +$('#ideaCount').value || 5));
  task('Reading your channel and planning shorts…', async () => {
    const r = await call('channel_ideas', { count });
    const ideas = arr(r.ideas);
    if (ideas.length) $('#topics').value = ideas.join('\n');
    if (arr(r.tags).length) $('#createTags').value = arr(r.tags).join(', ');
    settings.channel_about = r.about || settings.channel_about;
    showAbout();
    toast(`${ideas.length} ideas for your channel. Edit them, then press Generate.`);
  });
};
function showAbout() {
  $('#channelAbout').textContent = settings.channel_about ? `Scripts are written for your channel: ${settings.channel_about}` : '';
}

/* ---------- settings: models per job ---------- */
const TASKS = [['script', 'Scripts'], ['research', 'Research & rebrand'], ['clips', 'Clip moments'], ['replies', 'Comment replies']];
const modelCache = {};
async function fillModels(writer) {
  if (!writer || modelCache[writer]) return;
  modelCache[writer] = await call('list_models', { writer }, { quiet: true }).catch(() => []);
  $(`#modelList-${writer}`).innerHTML = arr(modelCache[writer]).map((m) => `<option value="${esc(m)}">`).join('');
}
function renderTaskModels() {
  const tm = (settings.task_models ||= {});
  $('#taskModels').innerHTML = TASKS.map(([k, label]) => {
    const t = tm[k] || { writer: '', model: '' };
    return `<div class="task-row" data-task="${k}"><span>${label}</span>
      <select data-f="writer"><option value="">Default AI</option>${WRITERS.map((w) => `<option value="${w.v}" ${t.writer === w.v ? 'selected' : ''}>${w.name}</option>`).join('')}</select>
      <input data-f="model" value="${esc(t.model)}" list="modelList-${esc(t.writer || settings.writer)}" placeholder="Default model" ${t.writer ? '' : 'disabled'}></div>`;
  }).join('');
  TASKS.forEach(([k]) => fillModels(tm[k]?.writer || settings.writer));
  $$('#taskModels .task-row').forEach((row) => {
    const k = row.dataset.task, sel = $('select', row), inp = $('input', row);
    const save = () => {
      tm[k] = { writer: sel.value, model: sel.value ? inp.value.trim() : '' };
      saveSoon();
      loadUsage(false);
    };
    sel.onchange = () => {
      inp.disabled = !sel.value;
      inp.value = '';
      inp.setAttribute('list', `modelList-${sel.value || settings.writer}`);
      fillModels(sel.value);
      save();
    };
    inp.oninput = save;
  });
}

/* ---------- usage (sidebar + details) ---------- */
let usage = [];
const fmtTok = (n) => (n ? num(n) : '0');
const meterCls = (u) => (u >= 90 ? 'full' : u >= 70 ? 'warn' : '');
async function loadUsage(fresh) {
  usage = arr(await call('usage_summary', { fresh }, { quiet: true }).catch(() => []));
  const shown = usage.filter((p) => p.active || (p.installed && p.windows.length));
  setHTML($('#usage'), shown.length
    ? shown.map((p) => {
        const u = p.used;
        const right = u != null ? `${Math.round(u)}% used` : p.id === 'ollama' ? 'local' : `${p.calls_day} calls today`;
        return `<div class="u-row"><div class="u-top"><b>${esc(p.name)}</b><span>${esc(right)}</span></div>${u != null ? `<div class="meter ${meterCls(u)}"><i style="width:${Math.min(100, u)}%"></i></div>` : ''}</div>`;
      }).join('')
    : '<div class="u-top">AI usage</div>');
  renderSwap();
  if (!$('#usageModal').classList.contains('hidden')) renderUsageModal();
}
function renderUsageModal() {
  const jobsFor = (id) => TASKS.filter(([k]) => ((settings.task_models || {})[k]?.writer || settings.writer) === id).map(([, l]) => l);
  $('#usageBody').innerHTML = usage
    .filter((p) => p.installed || p.active)
    .map((p) => {
      const est = typeof p.estimate === 'number' ? `≈ ${p.estimate} more shorts` : p.estimate;
      const used = jobsFor(p.id);
      return `<div class="u-card"><div class="row between"><h3 style="margin:0">${esc(p.name)}</h3><span class="muted small">${used.length ? `Used for: ${esc(used.join(', '))}` : 'Not used by any job'}</span></div>
        ${arr(p.windows).map((w) => `<div class="u-win"><div class="row between"><span>${esc(w.label)}</span><span>${Math.round(w.used)}% used${w.resets ? ` · resets ${esc(w.resets)}` : w.resets_at ? ` · resets ${esc(fmt(new Date(w.resets_at * 1000)))}` : ''}</span></div><div class="meter ${meterCls(w.used)}"><i style="width:${Math.min(100, w.used)}%"></i></div></div>`).join('')}
        <div class="row between" style="margin-top:10px"><div><div class="est" style="${typeof p.estimate === 'number' ? '' : 'font-size:15px'}">${esc(est)}</div><div class="muted small">${p.per_short ? `about ${p.per_short.toFixed(1)}% of the limit per short (learned from your batches)` : typeof p.estimate === 'number' ? '' : ''}</div></div>
        <div class="muted small" style="text-align:right">${p.avg_tokens ? `<b style="color:var(--text)">≈ ${num(p.avg_tokens)} tokens per short</b><br>` : ""}This app, last 24 h: ${p.calls_day} calls · ${fmtTok(p.tokens_day)} tokens<br>Last 7 days: ${p.calls_week} calls · ${fmtTok(p.tokens_week)} tokens</div></div></div>`;
    })
    .join('') + '<p class="note">Claude and ChatGPT report how much of your plan is used; the estimate divides what is left by what one short has cost so far. Gemini and OpenCode do not report remaining limits, so only this app\'s own usage is shown.</p>';
}
$('#usage').onclick = async () => {
  $('#usageModal').classList.remove('hidden');
  renderUsageModal();
};
$('#usageRefresh').onclick = () => loadUsage(true).then(() => toast('Usage refreshed'));
$('#usageClose').onclick = () => $('#usageModal').classList.add('hidden');
$('#usageModal').onclick = (e) => e.target.id === 'usageModal' && $('#usageModal').classList.add('hidden');

/* ---------- analytics ---------- */
const money = (n) => `$${n < 10 ? n.toFixed(2) : Math.round(n).toLocaleString()}`;
$('#btnAnalytics').onclick = () => {
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  task('Loading channel analytics…', async () => {
    const a = await call('analytics');
    renderAnalytics(a);
    log('Analytics updated');
  });
};
function renderAnalytics(a) {
  const rpm = a.rpm || 0, list = arr(a.list), hist = arr(a.history);
  const week = hist.find((h) => h.day <= hist[hist.length - 1].day - 7) || hist[0];
  const delta = (k) => (week && week !== hist[hist.length - 1] ? a[k] - week[k] : null);
  const since = (d) => (d == null ? 'Growth shows after a few days of refreshes' : `${d >= 0 ? '+' : ''}${num(d)} in the last 7 days`);
  const totalViews = Math.max(a.views, list.reduce((s, v) => s + v.views, 0)); // YouTube's channel total lags behind per-video counts
  const recent = list.filter((v) => Date.now() - new Date(v.published).getTime() < 28 * 864e5);
  const recentViews = recent.reduce((s, v) => s + v.views, 0);
  const shorts = list.filter((v) => v.duration && v.duration <= 180);
  const tiles = [
    ['Subscribers', a.hidden_subs ? 'Hidden' : num(a.subs), since(delta('subs'))],
    ['Total views', num(totalViews), since(delta('views'))],
    ['Views, last 28 days', num(recentViews), `${recent.length} uploads published in that time`],
    ['Est. revenue, last 28 days', money((recentViews / 1000) * rpm), `at $${rpm} per 1,000 views (set in Settings)`],
    ['Est. revenue, all time', money((totalViews / 1000) * rpm), `${num(a.videos)} videos · ${shorts.length} recent Shorts`],
  ];
  $('#anTiles').innerHTML = tiles.map(([k, v, d]) => `<div class="tile"><div class="k">${k}</div><div class="v">${esc(v)}</div><div class="d">${esc(d)}</div></div>`).join('');
  const max = Math.max(1, ...list.map((v) => v.views));
  $('#anNote').textContent = 'Shorts only earn once the channel is in the YouTube Partner Program';
  $('#anTable').innerHTML = list.length
    ? `<table class="an-table"><tr><th>Video</th><th class="num">Views</th><th class="num">Likes</th><th class="num">Comments</th><th class="num">Est. revenue</th></tr>
      ${list.map((v) => `<tr><td><img src="${esc(v.thumb)}" alt=""><a data-link="https://youtube.com/shorts/${esc(v.id)}">${esc(v.title)}</a>
        <span class="muted small"> · ${v.privacy === 'private' && v.publish_at ? `goes live ${esc(fmt(new Date(v.publish_at)))}` : esc(new Date(v.published).toLocaleDateString())}${v.by_app ? ' · made here' : ''}</span></td>
        <td class="num" title="${v.views.toLocaleString()} views">${num(v.views)}<span class="databar" style="width:${Math.round((60 * v.views) / max)}px"></span></td>
        <td class="num">${num(v.likes)}</td><td class="num">${num(v.comments)}</td><td class="num">${money((v.views / 1000) * rpm)}</td></tr>`).join('')}</table>`
    : '<div class="empty">No uploads yet.</div>';
}

/* ---------- quick AI swap (sidebar) ---------- */
function renderSwap() {
  const byId = Object.fromEntries(usage.map((p) => [p.id, p]));
  const mixed = Object.values(settings.task_models || {}).some((t) => t.writer && t.writer !== settings.writer);
  $('#aiSwap').innerHTML = (mixed ? '<option value="">Mixed (per job)</option>' : '') + WRITERS.map((w) => {
    const p = byId[w.v] || {};
    const note = p.used != null ? ` · ${Math.round(p.used)}% used` : w.tool && !info.tools[w.tool] ? ' · not installed' : '';
    return `<option value="${w.v}">${esc(w.name + note)}</option>`;
  }).join('');
  $('#aiSwap').value = mixed ? '' : settings.writer;
}
$('#aiSwap').onchange = async (e) => {
  const v = e.target.value;
  if (!v) return;
  settings.writer = v;
  settings.writer_model = '';
  settings.task_models = {}; // every job now uses the swapped-in AI
  await flushSave();
  syncSetting('writer');
  renderTaskModels();
  renderSwap();
  toast(`All jobs now use ${WRITERS.find((w) => w.v === v).name}`);
};
// A job stopped by a usage limit: point at the swap.
listen('log', (e) => {
  if (/usage limit|rate limit|limit reached|quota|HTTP 429/i.test(e.payload)) toast('Out of AI limit? Pick another AI in the sidebar (top left) and press Retry.', true);
});

/* ---------- live subs, views & likes (sidebar) + milestones ---------- */
let live = null, mon = null;
const SUB_STEPS = [10, 25, 50, 100, 250, 500, 1000, 2500, 5000, 10000, 25000, 50000, 100000, 250000, 500000, 1000000];
const milestoneOf = {
  views: (n) => Math.floor(n / 100) * 100, // every 100 views
  subs: (n) => SUB_STEPS.filter((s) => n >= s).pop() || 0,
  likes: (n) => Math.floor(n / 50) * 50, // every 50 likes
};
const LABEL = { views: 'views', subs: 'subscribers', likes: 'likes' };

/** Celebrate milestones crossed since last time (remembered across restarts; the first run just records). */
function checkMilestones(stats) {
  const seen = JSON.parse(localStorage.getItem('aiyt-milestones') || 'null');
  const now = Object.fromEntries(Object.keys(milestoneOf).map((k) => [k, milestoneOf[k](stats[k] || 0)]));
  if (seen) {
    const hits = Object.keys(now).filter((k) => now[k] > (seen[k] || 0) && now[k] > 0);
    // Subscribers matter most, then likes, then views: show the biggest news.
    const order = ['subs', 'likes', 'views'].filter((k) => hits.includes(k));
    if (order.length) celebrate(`${num(now[order[0]])} ${LABEL[order[0]]}!`, order.slice(1).map((k) => `${num(now[k])} ${LABEL[k]}`).join(' · '));
  }
  localStorage.setItem('aiyt-milestones', JSON.stringify(seen ? Object.fromEntries(Object.keys(now).map((k) => [k, Math.max(now[k], seen[k] || 0)])) : now));
}

function celebrate(title, sub) {
  log(`Milestone: ${title}${sub ? ` (${sub})` : ''}`);
  const box = document.createElement('div');
  box.className = 'celebrate';
  box.innerHTML = `<div class="cele-card"><div class="cele-title">${esc(title)}</div>${sub ? `<div class="cele-sub">${esc(sub)}</div>` : ''}</div>`;
  // Confetti unless the user chose to follow Windows' "reduce motion" setting (Settings → Advanced).
  const confetti = (localStorage.getItem('aiyt-confetti') || 'on') === 'on' || !matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (confetti) {
    const colors = ['#ff2d55', '#7c3aed', '#f59e0b', '#22c55e', '#3b82f6', '#ffffff'];
    for (let i = 0; i < 90; i++) {
      const c = document.createElement('i');
      c.style.left = `${Math.random() * 100}%`;
      c.style.background = colors[i % colors.length];
      c.style.animationDelay = `${Math.random() * 0.6}s`;
      c.style.animationDuration = `${2 + Math.random() * 1.5}s`;
      c.style.transform = `rotate(${Math.random() * 360}deg)`;
      box.append(c);
    }
  }
  box.onclick = () => box.remove();
  document.body.append(box);
  setTimeout(() => box.remove(), 4500);
}

/** Progress (0-1) towards a tier: subscribers plus the better of Shorts views or watch hours. */
function tierProgress(m, t) {
  const subs = Math.min(1, (m.subs || 0) / t.subs);
  const reach = Math.max(Math.min(1, (m.shorts_views_90 || 0) / t.shorts_views), Math.min(1, (m.watch_hours_365 || 0) / t.watch_hours));
  const ups = t.uploads ? Math.min(1, (m.uploads_90 || 0) / t.uploads) : 1;
  return { subs, reach, ups, all: Math.min(subs, reach, ups) };
}
const eta = (left, perDay) => (left <= 0 ? 'reached ✓' : perDay > 0 ? `≈ ${fmtDays(left / perDay)} at your current pace` : 'needs a few days of data');
const fmtDays = (d) => (d < 1 ? 'under a day' : d < 60 ? `${Math.ceil(d)} days` : d < 730 ? `${Math.round(d / 30)} months` : `${(d / 365).toFixed(1)} years`);

// Sidebar numbers: a cheap call (2 quota units) every minute while the app is on screen.
let liveAt = 0, monAt = 0;
async function loadLive() {
  if (!info.connected || document.hidden) return $('#liveStats').classList.toggle('hidden', !info.connected);
  const m = await call('live_stats', {}, { quiet: true }).catch(() => null);
  if (!m) return;
  // YouTube sometimes answers from a slightly older cache: never let views jump backwards.
  const stats = { subs: m.subs, views: Math.max(m.views || 0, (live && live.views) || 0), likes: m.likes };
  const bump = (el, now, before) => {
    el.textContent = now == null ? 'Hidden' : Number(now).toLocaleString();
    if (before != null && now > before) {
      el.classList.add('up');
      setTimeout(() => el.classList.remove('up'), 4000);
    }
  };
  bump($('#liveSubs'), stats.subs, live?.subs);
  bump($('#liveViews'), stats.views, live?.views);
  bump($('#liveLikes'), stats.likes, live?.likes);
  live = stats;
  liveAt = Date.now();
  updateLiveAge();
  checkMilestones(stats);
  $('#liveStats').classList.remove('hidden');
  if (Date.now() - monAt > 600000) loadMon();
}
// Partner Program progress: the heavier report, every 10 minutes (and whenever the Analytics page opens).
async function loadMon() {
  if (!info.connected) return;
  const m = await call('monetization', {}, { quiet: true }).catch(() => null);
  if (!m) return;
  mon = m;
  monAt = Date.now();
  const first = arr(m.tiers)[0];
  if (first) {
    const p = tierProgress(m, first);
    $('#liveMon').innerHTML = `<div class="u-top"><span>Monetization</span><span>${(p.all * 100).toFixed(p.all < 0.01 ? 2 : p.all < 0.1 ? 1 : 0)}%</span></div><div class="meter"><i style="width:${Math.max(1, p.all * 100)}%"></i></div>`;
  }
  if ($('#page-analytics').classList.contains('active')) renderMonetization();
}
function updateLiveAge() {
  if (!liveAt) return;
  const s = Math.round((Date.now() - liveAt) / 1000);
  setText($('#liveAge'), `updated ${s < 60 ? 'just now' : `${Math.round(s / 60)} min ago`} · YouTube's public numbers trail Studio by a few minutes`);
}
$('#liveStats').onclick = () => Promise.all([loadLive(), loadMon()]).then(() => toast('Live stats refreshed'));
// Every minute while the app is on screen, and on returning to it.
// Every 5 minutes (each refresh costs ~3 YouTube quota units; every minute used ~2,900 a day, nearly two uploads' worth).
setInterval(loadLive, 5 * 60000);
setInterval(updateLiveAge, 15000);
document.addEventListener('visibilitychange', () => !document.hidden && loadLive());

/* ---------- monetization forecast + winning formula (Analytics page) ---------- */
let fc = null, fcLoading = false;
async function loadForecast() {
  if (!info.connected || fcLoading) return;
  fcLoading = true;
  fc = await call('forecast', {}, { quiet: true }).catch((e) => ({ error: String(e) }));
  fcLoading = false;
  renderMonetization();
}
function whenText(d) {
  if (d == null) return 'not within 2 years';
  if (d === 0) return 'already there ✓';
  return `${new Date(Date.now() + d * 864e5).toLocaleDateString([], { day: 'numeric', month: 'short', year: 'numeric' })} · in ${d} days`;
}
function forecastHtml() {
  if (!fc) return '<p class="note">Working out your forecast…</p>';
  if (fc.error) return `<p class="note err">Forecast unavailable: ${esc(fc.error)}</p>`;
  const sc = arr(fc.scenarios), tiers = arr(sc[0] && sc[0].tiers);
  return `<h4 style="margin:16px 0 6px">Forecast</h4>
    <div class="muted small">From ${esc(fc.basis)}: about <b>${num(fc.views_per_day)}</b> views and <b>${esc(fc.subs_per_day)}</b> subscribers a day.
      At your RPM (${money(Number(fc.rpm || 0))} per 1,000 views) that pace would earn about <b>${money(Number(fc.monthly_revenue_now || 0))}/month</b> once monetized.</div>
    <table class="fc"><tr><th></th>${sc.map((s) => `<th>${esc(s.name)}${s.per_short ? `<div class="muted small">~${num(s.per_short)} views per short, ${num(s.views_per_day)}/day</div>` : ''}</th>`).join('')}</tr>
    ${tiers.map((t, i) => `<tr><td><b>${esc(t.name)}</b><div class="muted small">needs ~${num(t.views_needed_per_day)} Shorts views a day (90-day total)</div></td>${sc.map((s) => {
      const x = arr(s.tiers)[i] || {};
      return `<td>${esc(whenText(x.eta_days))}${x.monthly_revenue != null && t.name.includes('Full') ? `<div class="muted small">then about ${money(Number(x.monthly_revenue || 0))}/month</div>` : ''}</td>`;
    }).join('')}</tr>`).join('')}</table>
    ${sc.length < 2 ? '<p class="note">Analyse your best shorts below to see the forecast if you post your winning formula every day.</p>' : '<p class="note">Formula scenario: each new short gets the views of your typical top short, ramping up over two weeks. Estimates, not promises.</p>'}`;
}

let formula = null;
function renderFormula() {
  const f = formula;
  if (!f) return;
  const g = f.formula || {}, row = (k, v) => (v ? `<tr><td class="muted">${k}</td><td>${esc(Array.isArray(v) ? v.join(' → ') : v)}</td></tr>` : '');
  const sug = arr(f.suggestions);
  $('#formulaBody').innerHTML = `<p style="color:var(--text)">${esc(f.summary)}</p>
    <h4 style="margin:12px 0 6px">${esc(g.name || 'Your formula')}</h4>
    <table class="fc formula">${row('Title', g.title_pattern)}${row('Opening line', g.hook)}${row('Structure', arr(g.structure))}${row('Length', g.length_seconds ? `${g.length_seconds} seconds` : '')}
      ${row('Pacing', g.pacing)}${row('Tone', g.tone)}${row('Visuals', g.visuals)}${row('Thumbnail text', g.thumbnail_text)}${row('Winning topics', arr(g.topics).join(', '))}${row('Avoid', arr(g.avoid).join('; '))}</table>
    <details><summary>Why: what the numbers show (${num(f.shorts)} shorts compared)</summary><ul>${arr(f.evidence).map((e) => `<li>${esc(e)}</li>`).join('')}</ul>
      ${f.posting ? `<p>${esc(f.posting)}</p>` : ''}<p>Your top shorts: ${arr(f.top).map((t) => `${esc(t.title)} (${num(t.per_day)}/day${t.avg_view_pct ? `, watched ${Math.round(t.avg_view_pct)}%` : ''})`).join(' · ')}</p></details>
    <h4 style="margin:14px 0 6px">Make more exactly like this</h4>
    ${arr(f.top_visuals).filter((v) => v === 'clip from another video').length * 2 > arr(f.top_visuals).length ? '<p class="note" style="margin:0 0 8px">Your winners are clips of other videos, so each new short is made the same way: the app finds the most-viewed fresh Creative Commons video for the topic and clips it in your formula.</p>' : ''}
    <div class="sugs">${sug.map((x, i) => `<label class="sug ${x.used ? 'used' : ''}"><input type="checkbox" data-sug="${i}" ${x.used ? '' : 'checked'}>
      <div><b>${esc(x.title || x.topic)}</b><div class="muted small">“${esc(x.hook)}” · ${esc(x.why)}</div></div>
      <span class="badge good">${num(x.predicted_views && x.predicted_views.low)}–${num(x.predicted_views && x.predicted_views.high)} views</span></label>`).join('')}</div>
    <div class="row between wrap" style="margin-top:10px">
      <div class="row wrap"><label class="row small"><input type="checkbox" id="fmUpload"> Upload each as soon as it is ready</label>
        <label class="row small"><input type="checkbox" id="fmAuto" ${f.use_for_auto ? 'checked' : ''}> Autopilot follows this formula</label></div>
      <button class="primary" id="btnFormulaMake">Make the ticked shorts</button></div>
    <p class="note">Analysed ${esc(new Date((f.analysed_at || 0) * 1000).toLocaleString())}. Re-analyse after a few new uploads: the formula improves as you post.</p>`;
  $('#fmAuto').onchange = (e) => call('formula_auto', { on: e.target.checked }).then(() => toast(e.target.checked ? 'Autopilot will make the formula’s shorts first' : 'Autopilot back to trend picks'));
  $('#btnFormulaMake').onclick = () => {
    const topics = $$('#formulaBody [data-sug]:checked').map((c) => sug[c.dataset.sug].topic).filter(Boolean);
    if (!topics.length) return toast('Tick at least one short to make', true);
    task(`Making ${topics.length} short(s) with your winning formula…`, async () => {
      const made = await call('formula_make', { topics, autoUpload: $('#fmUpload').checked });
      toast(`${made} short(s) made with your formula. Review them in the Library.`);
      formula = await call('formula_get');
      renderFormula();
    });
  };
}
$('#btnFormula').onclick = () => {
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  task('Analysing your best shorts…', async () => {
    formula = await call('formula_analyse');
    renderFormula();
    loadForecast();
    log('Winning formula ready');
  });
};
async function loadFormula() {
  formula = await call('formula_get', {}, { quiet: true }).catch(() => null);
  renderFormula();
}

/* ---------- road to monetization (Analytics page) ---------- */
function renderMonetization() {
  const m = mon;
  if (!m) return;
  const bar = (label, have, need, perDay, unit = '') => {
    const pct = Math.min(100, (100 * have) / need);
    return `<div class="mon-row"><div class="row between"><span>${label}</span><span><b>${num(have)}</b> / ${num(need)}${unit}</span></div>
      <div class="meter big ${pct >= 100 ? 'done' : ''}"><i style="width:${Math.max(0.8, pct)}%"></i></div><div class="muted small">${esc(eta(need - have, perDay))}</div></div>`;
  };
  const viewsPerDay = m.views_per_day || 0;
  $('#monCard').innerHTML = `<div class="row between"><h3 style="margin:0">Road to monetization</h3><span class="muted small">${m.exact ? 'Exact numbers from YouTube Analytics' : 'Shorts views are estimated from your recent uploads (reconnect YouTube for exact numbers)'}</span></div>
    <div class="grid2" style="margin-top:10px">${arr(m.tiers).map((t) => {
      const p = tierProgress(m, t);
      return `<div class="tier ${p.all >= 1 ? 'done' : ''}"><div class="row between"><b>${esc(t.name)}</b><span class="badge ${p.all >= 1 ? 'good' : 'mid'}">${(p.all * 100).toFixed(p.all < 0.01 ? 2 : p.all < 0.1 ? 1 : 0)}%</span></div>
        <div class="muted small" style="margin:2px 0 8px">${esc(t.unlocks)}</div>
        ${bar('Subscribers', m.subs || 0, t.subs, m.subs_per_day || 0)}
        ${bar('Shorts views (last 90 days)', m.shorts_views_90 || 0, t.shorts_views, viewsPerDay)}
        ${m.exact ? `<div class="muted small">or ${num(m.watch_hours_365)} / ${num(t.watch_hours)} long-form watch hours (12 months)</div>` : ''}
        ${t.uploads ? `<div class="muted small">${m.uploads_90 >= t.uploads ? '✓' : '○'} ${m.uploads_90}/${t.uploads} public uploads in the last 90 days</div>` : ''}</div>`;
    }).join('')}</div>
    ${forecastHtml()}
    <p class="note">YouTube's thresholds can change and vary by country: check YouTube Studio → Earn.</p>`;
}

/* ---------- Kokoro voices + voice preview ---------- */
const VOICE_KIND = { af: 'US female', am: 'US male', bf: 'UK female', bm: 'UK male' };

/* ---------- which voice each channel speaks with, and the suggested one ---------- */
let voices = [];
const cap = (s) => String(s || '').replace(/^./, (c) => c.toUpperCase());
function voiceLabel(engine, id) {
  if (engine === 'kokoro') return `Kokoro · ${cap(String(id).split('_')[1])} (${VOICE_KIND[String(id).slice(0, 2)] || 'voice'})`;
  if (engine === 'piper') { const [lang, name] = String(id).split('-'); return `Piper · ${cap(String(name || '').replace('_', ' '))} (${lang === 'en_GB' ? 'UK' : 'US'})`; }
  if (engine === 'gemini') return `Gemini voice · ${id || 'Puck'}`;
  if (engine === 'local') return 'Computer voice (basic)';
  return engine || 'not set';
}
/** The channel's voice as it is now (the selected channel's straight from its settings, so a change shows at once). */
function voiceOf(c) {
  if (!c) return { engine: '', voice: '' };
  if (!c.selected) return c;
  const engine = settings.voice || c.engine;
  return { ...c, engine, voice: engine === 'kokoro' ? settings.kokoro_voice : engine === 'piper' ? settings.piper_voice : engine === 'gemini' ? settings.gemini_voice : '' };
}
function voicePanel(c, big) {
  if (!c) return '';
  const v = voiceOf(c), t = c.tip, same = t && t.engine === v.engine && t.voice === v.voice;
  const play = (engine, id) => `<button class="ghost small" data-vplay="${esc(engine)}" data-vid="${esc(id)}" title="Listen">▶</button>`;
  return `<div class="voice-now"><span>${big ? 'This channel speaks with' : `Voice for <b>${esc(c.title)}</b>:`}</span> <b class="voice-name">${esc(voiceLabel(v.engine, v.voice))}</b>${v.engine === 'kokoro' || v.engine === 'piper' ? play(v.engine, v.voice) : ''}
    ${c.story ? `<span class="muted small">· story narrator ${esc(voiceLabel('kokoro', c.narrator))}</span>` : ''}</div>
    ${!t ? '<div class="voice-tip muted small">The AI is choosing a voice for this channel…</div>'
      : same ? `<div class="voice-tip ok small">✓ ${t.by === 'ai' ? 'The AI' : 'The app'} recommends this voice: ${esc(t.why)}</div>`
      : `<div class="voice-tip small">${t.by === 'ai' ? 'The AI recommends' : 'Suggested'} <b>${esc(voiceLabel(t.engine, t.voice))}</b>${play(t.engine, t.voice)} ${esc(t.why)} <button class="small primary" data-vuse="${esc(c.id)}">Use it</button></div>`}`;
}
function renderVoices() {
  const sel = voices.find((c) => c.selected);
  $$('[data-voice-slot]').forEach((el) => {
    const html = voicePanel(sel, el.classList.contains('big'));
    if (el.dataset.html !== html) el.innerHTML = el.dataset.html = html;
  });
  $('#voiceTable').innerHTML = voices.map((c) => {
    const v = voiceOf(c), t = c.tip, same = t && t.engine === v.engine && t.voice === v.voice;
    return `<div class="voice-row"><b class="ellip">${esc(c.title)}</b><span>${esc(voiceLabel(v.engine, v.voice))}</span>
      <span class="small ${same ? 'ok' : 'muted'}">${!t ? 'choosing…' : same ? '✓ recommended' : `${t.by === 'ai' ? 'AI' : 'suggested'}: ${esc(voiceLabel(t.engine, t.voice))}`}</span>
      <span>${t && !same ? `<button class="small" data-vuse="${esc(c.id)}">Use it</button>` : ''}<button class="ghost small" data-vask="${esc(c.id)}" title="Ask the AI again">↻</button></span></div>`;
  }).join('') + (voices.some((c) => c.tip && !(c.tip.engine === voiceOf(c).engine && c.tip.voice === voiceOf(c).voice)) ? '<div class="row end"><button id="vUseAll">Use every recommended voice</button></div>' : '');
  $$('[data-voice-table-copy]').forEach((el) => (el.innerHTML = $('#voiceTable').innerHTML));
  $$('[data-voice-news]').forEach((el) => {
    const c = voices.find((x) => x.id === el.dataset.voiceNews);
    el.textContent = c ? `Voice: ${voiceLabel(voiceOf(c).engine, voiceOf(c).voice)}` : '';
  });
}
async function loadVoices() {
  const r = await call('voice_overview', {}, { quiet: true }).catch(() => null);
  if (!r) return;
  voices = arr(r);
  renderVoices();
}
async function useVoice(id) {
  const c = voices.find((x) => x.id === id);
  if (!c || !c.tip) return;
  await call('voice_apply', { id, engine: c.tip.engine, voice: c.tip.voice });
  if (c.selected) {
    settings.voice = c.tip.engine;
    if (c.tip.engine === 'kokoro') settings.kokoro_voice = c.tip.voice; else settings.piper_voice = c.tip.voice;
    ['voice', 'kokoro_voice', 'piper_voice'].forEach(syncSetting);
  }
  toast(`${c.title} now speaks with ${voiceLabel(c.tip.engine, c.tip.voice)}`);
  await loadVoices();
}
document.addEventListener('click', async (e) => {
  const play = e.target.closest('[data-vplay]'), use = e.target.closest('[data-vuse]'), ask = e.target.closest('[data-vask]');
  if (play) return task('Making a voice preview…', async () => {
    const path = await call('preview_voice', { voice: play.dataset.vplay, id: play.dataset.vid });
    if (previewAudio) previewAudio.pause();
    previewAudio = new Audio(fresh(convertFileSrc(path)));
    await previewAudio.play();
  });
  if (use) return useVoice(use.dataset.vuse).catch((err) => toast(String(err), true));
  if (ask) return task('Asking the AI which voice fits…', async () => {
    await call('voice_suggest', { id: ask.dataset.vask });
    await loadVoices();
  });
  if (e.target.id === 'vUseAll') {
    for (const c of voices) if (c.tip && !(c.tip.engine === voiceOf(c).engine && c.tip.voice === voiceOf(c).voice)) await useVoice(c.id).catch((err) => toast(String(err), true));
  }
});
// A panel above every button that makes shorts, so you always see (and can change) the voice before you start.
for (const sel of ['#btnGenerate', '#drMake', '#btnFlow', '#btnAutoNow', '#btnAutopilot', '#btnMakeClips', '#btnVodMake', '#btnFormula', '#qGo', '#stIdea']) {
  const el = $(sel);
  if (!el) continue;
  const slot = document.createElement('div');
  slot.className = 'voice-slot';
  slot.dataset.voiceSlot = '';
  (el.closest('.row') || el).before(slot);
}
{
  const fp = $('#fpOn') && $('#fpOn').closest('.card');
  if (fp) fp.insertAdjacentHTML('beforeend', '<details class="voice-all"><summary class="small">Voices the autopilot uses, per channel</summary><div data-voice-table-copy></div></details>');
}
listen('voice-tips', loadVoices);
$$('[data-setting="voice"], [data-setting="kokoro_voice"], [data-setting="piper_voice"]').forEach((el) => el.addEventListener('change', () => setTimeout(renderVoices, 50)));
async function loadKokoroVoices() {
  const list = arr(await call('kokoro_voices', {}, { quiet: true }).catch(() => []));
  const label = (v) => `${v.split('_')[1].replace(/^./, (c) => c.toUpperCase())} · ${VOICE_KIND[v.slice(0, 2)] || ''}${v === 'bf_emma' ? ' (default)' : ''}`;
  $('#kokoroVoices').innerHTML = list.map((v) => `<option value="${esc(v)}">${esc(label(v))}</option>`).join('');
  $('#kokoroVoices').value = settings.kokoro_voice || 'bf_emma';
  $('#stNarrator').innerHTML = $('#kokoroVoices').innerHTML;
  $('#stNarrator').value = (story.prefs && story.prefs.narrator_voice) || 'bm_george';
}
let previewAudio = null;
$$('.btnPreview').forEach((b) => (b.onclick = () => task('Making a voice preview (Kokoro is set up once if it is not on this PC yet)…', async () => {
  const path = await call('preview_voice', { voice: b.dataset.voice || null });
  if (previewAudio) previewAudio.pause();
  previewAudio = new Audio(fresh(convertFileSrc(path)));
  await previewAudio.play();
  log('▶ Playing voice preview');
})));

/* ---------- Piper voices + GPU pack ---------- */
async function loadPiperVoices() {
  const list = arr(await call('piper_voices', {}, { quiet: true }).catch(() => []));
  const label = (v) => {
    const [lang, name] = v.split('-');
    return `${name.replace('_', ' ').replace(/^./, (c) => c.toUpperCase())} · ${lang === 'en_GB' ? 'UK' : 'US'}${v === 'en_US-lessac-medium' ? ' (best)' : ''}`;
  };
  $('#piperVoices').innerHTML = list.map((v) => `<option value="${esc(v)}">${esc(label(v))}</option>`).join('');
  $('#piperVoices').value = settings.piper_voice || 'en_US-lessac-medium';
}
async function renderGpu() {
  const g = await call('gpu_status', {}, { quiet: true }).catch(() => ({}));
  $('#gpuState').textContent = !g.nvidia ? 'no NVIDIA GPU found' : g.cuda ? '✓ ready: local voices use your GPU' : 'NVIDIA GPU found, pack not installed';
  $('#btnGpuSetup').disabled = !g.nvidia || g.cuda;
  if (g.cuda) $('#btnGpuSetup').textContent = 'GPU voices installed';
}
$('#btnGpuSetup').onclick = () => task('Setting up GPU voices: downloading NVIDIA CUDA + cuDNN (~2.6 GB)…', async () => {
  await call('setup_gpu_voice');
  toast('GPU voices ready. Kokoro and Piper now run on your GPU.');
  renderGpu();
});

/* ---------- trends (Google + YouTube) ---------- */
let trendData = { google: [], youtube: [] };
const addTopic = (t) => {
  const box = $('#topics');
  box.value = (box.value.trim() ? box.value.trim() + '\n' : '') + t;
  toast('Added to Create. Open Create and press Generate.');
};
function renderTrends() {
  $('#trGoogle').innerHTML = trendData.google.length
    ? trendData.google.slice(0, 25).map((t) => `<div class="tr-row"><div><div class="t">${esc(t.title)}</div>
        <div class="n">${arr(t.news).slice(0, 1).map((n) => `<a data-link="${esc(n.url)}">${esc(n.title)}</a> · ${esc(n.source)}`).join('')}</div></div>
        <div class="acts"><span class="badge good">${esc(t.traffic)}</span></div></div>`).join('')
    : 'No data.';
  const yt = trendData.youtube.filter((v) => !$('#trShorts').checked || v.duration <= 180);
  $('#trYoutube').innerHTML = yt.length
    ? yt.slice(0, 20).map((v) => `<div class="tr-row"><div class="mini"><img src="${esc(v.thumb)}" alt=""><div><div class="t">${esc(v.title)}</div>
        <div class="n">${esc(v.channel)} · ${num(v.views)} views · ${num(v.likes)} likes · ${mmss(v.duration)}</div></div></div>
        <div class="acts"><button data-act="why" data-url="${esc(v.url)}">Why it works</button></div></div>`).join('')
    : `<div class="muted small">${trendData.youtube.length ? 'No Shorts-length videos in this chart; untick "Shorts only".' : ''}</div>`;
}
$('#trShorts').onchange = renderTrends;
$('#btnTrends').onclick = () => task('Loading what is trending…', async () => {
  trendData = await call('trends_now', { geo: $('#trGeo').value, category: $('#trCat').value });
  trendData.google = arr(trendData.google);
  trendData.youtube = arr(trendData.youtube);
  $('#trNote').textContent = trendData.note || '';
  renderTrends();
  renderNiche();
  log(`Trends: ${trendData.google.length} rising searches, ${trendData.youtube.length} trending videos`);
});
['#trGeo', '#trCat'].forEach((s) => ($(s).onchange = () => $('#btnTrends').click()));
$('#btnPicks').onclick = () => task('Finding trends that fit your channel…', async () => {
  if (!trendData.google.length && !trendData.youtube.length) {
    trendData = await call('trends_now', { geo: $('#trGeo').value, category: $('#trCat').value });
    trendData.google = arr(trendData.google);
    trendData.youtube = arr(trendData.youtube);
    renderTrends();
  }
  const r = await call('trend_picks', { google: trendData.google, youtube: trendData.youtube, niche: arr(trendData.niche_videos) });
  const picks = arr(r.picks);
  $('#trPicks').innerHTML = `<div class="card"><div class="row between"><h3>AI picks for your channel</h3><button class="primary" id="btnPickAll">Make all ${picks.length}</button></div>
    ${picks.map((p, i) => `<div class="tr-row"><div><div class="t">${esc(p.topic)}</div><div class="n">${esc(p.trend)} · ${esc(p.why)}</div></div>
      <div class="acts"><span class="badge ${p.urgency === 'today' ? 'bad' : 'mid'}">${esc(p.urgency)}</span><button data-pick="${i}">Make</button></div></div>`).join('')}</div>`;
  $$('#trPicks [data-pick]').forEach((b) => (b.onclick = () => addTopic(picks[b.dataset.pick].topic)));
  $('#btnPickAll').onclick = () => task(`Generating ${picks.length} trend shorts…`, async () => {
    await call('generate', { topics: picks.map((p) => p.topic), tags: [] });
    toast('Done. Review them in the Library.');
  });
});
$('#trYoutube').onclick = (e) => {
  const b = e.target.closest('[data-act="why"]');
  if (!b) return;
  $('#wUrl').value = b.dataset.url;
  $('#btnWatch').click();
  $('#wUrl').scrollIntoView({ behavior: 'smooth' });
};

/* ---------- why does this video work? ---------- */
$('#btnWatch').onclick = () => {
  const url = $('#wUrl').value.trim();
  if (!url) return toast('Paste a video link', true);
  task('Watching the video for you…', async () => {
    const r = await call('watch_video', { url });
    const m = r.metrics || {};
    $('#wReport').innerHTML = `<h3 style="margin-top:18px">${esc(r.title)} <span class="muted small">· ${esc(r.creator)}</span></h3>
      <div class="tiles">${[
        ['Cuts per minute', m.cuts_per_minute], ['Avg shot', `${m.avg_shot_seconds}s`], ['Words per minute', m.words_per_minute],
        ['First cut at', m.first_cut_at != null ? `${Number(m.first_cut_at).toFixed(1)}s` : 'none'], ['Views', m.views != null ? num(m.views) : '–'],
      ].map(([k, v]) => `<div class="tile"><div class="k">${k}</div><div class="v">${esc(v)}</div></div>`).join('')}</div>
      <div class="frames">${arr(r.frames).map((f) => `<img src="${esc(convertFileSrc(f))}" alt="">`).join('')}</div>
      <p><b>Verdict:</b> ${esc(r.verdict)}</p>
      <p><b>Hook (first 3 s):</b> ${esc(r.hook?.what)} <span class="muted">${esc(r.hook?.why)}</span></p>
      <div class="grid2"><div><h3>Structure</h3><ul class="beats">${arr(r.structure).map((b) => `<li><b>${esc(b.time)}</b>${esc(b.beat)}</li>`).join('')}</ul>
        <p><b>Pacing:</b> ${esc(r.pacing)}</p><p><b>Emotion:</b> ${esc(r.emotion)}</p><p><b>Call to action:</b> ${esc(r.cta)}</p></div>
        <div><h3>Retention tricks</h3><ul>${arr(r.retention).map((x) => `<li>${esc(x)}</li>`).join('')}</ul>
        <h3>Copy this</h3><ul>${arr(r.copy_this).map((x) => `<li>${esc(x)}</li>`).join('')}</ul></div></div>
      <h3>Shorts using this formula</h3>${arr(r.ideas).map((x, i) => `<div class="tr-row"><div class="t">${esc(x)}</div><div class="acts"><button data-idea="${i}">Make</button></div></div>`).join('')}`;
    $$('#wReport [data-idea]').forEach((b) => (b.onclick = () => addTopic(arr(r.ideas)[b.dataset.idea])));
    log('Analysis ready');
  });
};

/* ---------- studio stats (YouTube Analytics) ---------- */
$('#btnStudio').onclick = () => {
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  task('Loading Studio stats…', async () => {
    const r = await call('studio_insights', { days: +$('#stDays').value, advise: $('#stAdvice').checked });
    const t = r.totals || {}, pct = (x) => (x == null ? '–' : `${Math.round(x)}%`);
    const tiles = [
      ['Views', num(t.views)], ['Watch time', `${num(Math.round((t.estimatedMinutesWatched || 0) / 60))} h`],
      ['Avg view duration', mmss(t.averageViewDuration || 0)], ['Avg % viewed', pct(t.averageViewPercentage)],
      ['Subscribers', `${(t.subscribersGained || 0) - (t.subscribersLost || 0) >= 0 ? '+' : ''}${(t.subscribersGained || 0) - (t.subscribersLost || 0)}`],
      ['Shares', num(t.shares)],
    ];
    const traffic = arr(r.traffic), tmax = Math.max(1, ...traffic.map((x) => x.views || 0));
    const label = (k) => String(k || '').toLowerCase().replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase());
    const a = r.advice;
    $('#stBody').innerHTML = `<p class="note" style="margin:0 0 10px">${esc(r.start)} → ${esc(r.end)}</p>
      <div class="tiles">${tiles.map(([k, v]) => `<div class="tile"><div class="k">${k}</div><div class="v">${esc(v)}</div></div>`).join('')}</div>
      ${a ? `<div class="card"><h3>What performs</h3><p>${esc(a.summary)}</p><div class="grid2"><div><b>Working</b><ul>${arr(a.working).map((x) => `<li>${esc(x)}</li>`).join('')}</ul>
        <b>Fix</b><ul>${arr(a.fix).map((x) => `<li>${esc(x)}</li>`).join('')}</ul></div><div><b>Make next</b><ul>${arr(a.next).map((x) => `<li>${esc(x)}</li>`).join('')}</ul></div></div></div>` : ''}
      <div class="grid2" style="align-items:start"><div><h3>Where views come from</h3>${traffic.map((x) => `<div class="bar-row" title="${num(x.views)} views"><span>${esc(label(x.insightTrafficSourceType))}</span>
        <span class="bar" style="width:${Math.round((100 * (x.views || 0)) / tmax)}%"></span><span class="v">${num(x.views)}</span></div>`).join('') || '<p class="muted">No traffic yet.</p>'}</div>
      <div><h3>Retention by video</h3><table class="an-table"><tr><th>Video</th><th class="num">Views</th><th class="num">Avg % viewed</th></tr>
        ${arr(r.videos).map((v) => `<tr><td><a data-link="https://youtube.com/shorts/${esc(v.video)}">${esc(v.title || v.video)}</a></td><td class="num">${num(v.views)}</td><td class="num">${pct(v.averageViewPercentage)}</td></tr>`).join('')}</table></div></div>`;
    log('Studio stats loaded');
  });
};

/* ---------- Growth Director ---------- */
let dir = {};
const SEV = { blocker: 'bad', warning: 'mid', tip: '' };
const when = (t) => (t ? fmt(new Date(t * 1000)) : '–');
/** Escapes `text` and underlines each issue's exact quote in it (red blocker, amber warning, dotted tip). */
function underline(text, issues, field) {
  const base = esc(text || '');
  // Find every span in the original text first (non-overlapping), then build the markup once.
  const spans = [];
  for (const i of arr(issues)) {
    const q = i.quote && String(i.quote);
    if (!q || (field && i.field_path && i.field_path !== field)) continue;
    const e = esc(q), at = base.indexOf(e);
    if (at >= 0 && !spans.some((s) => at < s.end && at + e.length > s.at)) spans.push({ at, end: at + e.length, i });
  }
  spans.sort((a, b) => a.at - b.at);
  let out = '', pos = 0;
  for (const s of spans) {
    out += base.slice(pos, s.at) + `<mark class="u-${esc(s.i.severity || s.i.level)}" tabindex="0" title="${esc(s.i.reason || s.i.text)}${s.i.fix ? ' · Fix: ' + esc(s.i.fix) : ''}">${base.slice(s.at, s.end)}</mark>`;
    pos = s.end;
  }
  return out + base.slice(pos);
}
function issueList(issues) {
  const list = arr(issues);
  if (!list.length) return '';
  return `<ul class="issues">${list.map((i) => `<li tabindex="0"><span class="badge ${SEV[i.severity || i.level] ?? ''}">${esc(i.severity || i.level)}</span> ${esc(i.reason || i.text)}${i.quote ? ` <q>${esc(i.quote)}</q>` : ''}${i.fix ? `<div class="muted small">Fix: ${esc(i.fix)}</div>` : ''}</li>`).join('')}</ul>`;
}
const safeLink = (u) => /^https:\/\//.test(String(u || '')) ? `<a data-link="${esc(u)}">${esc(String(u).replace(/^https:\/\/(www\.)?/, '').slice(0, 48))}</a>` : '';
function evidenceLinks(ids) {
  const ev = arr(dir.brief && dir.brief.evidence);
  return arr(ids).map((id) => {
    const e = ev.find((x) => x.id === id);
    if (!e) return '';
    return `<span class="chip" title="${esc(e.claim || e.note || '')}">${esc(id)} ${e.url ? safeLink(e.url) : esc(e.title || '')}</span>`;
  }).join('');
}
function packageCard(p, best) {
  const x = p.extras || {}, s = p.script || {}, made = arr(dir.brief && dir.brief.made).includes(p.idea_id);
  const blocked = arr(p.issues).some((i) => i.severity === 'blocker');
  const hooks = arr(x.opening_hooks).map((h, k) => `<li${k === x.selected_hook_index ? ' class="sel"' : ''}>${esc(h)}</li>`).join('');
  const story = dir.story;
  return `<div class="card pkg${best ? ' best' : ''}" data-idea="${esc(p.idea_id)}">
    <div class="row between"><div><span class="badge ${p.confidence === 'high' ? 'good' : p.confidence === 'medium' ? 'mid' : ''}">${esc(p.confidence)} confidence</span> <b class="score">${num(p.score)}</b><span class="muted small">/100</span>
      <h3 style="margin:6px 0 2px">${underline(p.title || s.title, p.issues, 'title')}</h3><div class="muted small">${esc(p.premise || '')}</div></div>
      <div class="row">${made ? '<span class="badge good">made</span>' : story ? '<button class="primary" data-dact="make">Start this series</button>'
        : `<button data-dact="make" ${blocked ? 'disabled title="Fix the blocker first"' : ''}>Make</button><button class="primary" data-dact="post" ${blocked ? 'disabled' : ''} title="Make it and post it now">Make &amp; post</button>`}</div></div>
    <div class="ev">${evidenceLinks(x.evidence_ids)}</div>
    ${issueList(p.issues)}
    <details><summary>Script, hooks, titles and notes</summary>
      <p class="narr">${underline(s.narration, p.issues, 'narration')}</p>
      <div class="grid2"><div><b>Opening options</b><ol class="hooks">${hooks}</ol><b>Titles</b><ul>${arr(x.title_options).map((t) => `<li>${esc(t)}</li>`).join('')}</ul></div>
      <div><b>Length</b> ${num(x.target_seconds)} s · <b>Subscribe</b> ${esc(x.subscribe_reason || s.cta_line || '')}<br><b>For</b> ${esc(x.target_audience || '')}<br>
        <b>Visuals</b> ${arr(x.visual_editing_notes).map(esc).join(' · ')}<br><b>Captions</b> ${arr(x.caption_notes).map(esc).join(' · ')}<br>
        <b>Cover</b> ${esc(x.thumbnail_brief || s.thumbnail_text || '')}<br><b>Description</b> ${esc(s.description || '')}<br><b>Why</b> ${esc(x.confidence_reason || '')}</div></div>
      ${x.story ? `<b>Parts</b><ol>${arr(x.story.parts).map((pt) => `<li>${esc(pt.goal || '')} <span class="muted">→ ${esc(pt.cliffhanger || '')}</span></li>`).join('')}</ol>` : ''}
    </details></div>`;
}
async function loadDirector() {
  dir = await call('director_status', {}, { quiet: true }).catch(() => ({}));
  const b = dir.brief || {}, pk = arr(b.packages), approvedMode = dir.data_mode === 'approved';
  $('#drChan').textContent = $('#chanSel').selectedOptions[0]?.textContent || '';
  $('#drDaily').checked = dir.daily !== false;
  $('#drAutoPub').checked = !!dir.auto_publish;
  $('#drAutoPubNote').textContent = dir.auto_publish ? 'On: this channel posts by itself at its next slot' : 'Off: shorts wait in the Library for your approval';
  $('#drMake').value = String(dir.auto_make ?? 1);
  $('#drMode').value = approvedMode ? 'approved' : 'standard';
  $('#drModeNote').innerHTML = approvedMode
    ? 'Approved Analytics: breakout ratios, momentum, competitor proof and conversion are calculated from YouTube data. Only use this if your Google project accepted YouTube\'s derived-metrics terms (Analytics &amp; Reporting use case).'
    : 'Standard: YouTube numbers are shown as YouTube reports them; ideas are scored from live web sources, Google Trends and your own scripts. Breakout scoring needs YouTube\'s derived-metrics terms for your Google project: <a data-link="https://developers.google.com/youtube/terms/derived-metrics-policy">what that means</a>.';
  const q = dir.quota || {}, used = q.units || 0;
  $('#drState').innerHTML = `${dir.running ? '<span class="spinner" style="display:inline-block;vertical-align:middle"></span> Working now · ' : ''}Last brief ${when(b.at)}${b.revision > 1 ? ` (revision ${num(b.revision)})` : ''} · competitors checked ${when(dir.scanned_at)} · YouTube quota today ${num(used)} of ${num(dir.quota_limit)} units (${Math.round((100 * used) / (dir.quota_limit || 1))}%)${!dir.connected ? ' · <b>link this channel to YouTube first</b>' : ''}`;
  $('#drWarn').innerHTML = dir.paused_day != null && b.day === dir.paused_day ? '<div class="card smart small">⏸ Automatic making is paused for today: two Director shorts failed. Use Make to try one yourself.</div>' : '';
  $('#drBriefAt').textContent = b.at ? `${b.mode === 'approved' ? 'Approved Analytics' : 'Standard'} · ${when(b.at)}` : '';
  const best = pk.find((p) => p.idea_id === b.best);
  $('#drBest').innerHTML = best ? packageCard(best, true)
    : b.at ? `<b>No clear front-runner today.</b> ${esc(arr(b.missing_data).join('; ') || 'No idea reached 70 with medium or high confidence.')} Next brief tomorrow at 06:30, or press Run now.`
    : 'No brief yet. Press Run now, or leave it on: it writes one every morning at 06:30.';
  $('#drFill').textContent = b.at ? `${num(arr(b.ideas).length)} ideas · ${num(pk.length)} full packages${b.unfilled_packages ? ` · ${b.unfilled_packages} package slot(s) unfilled: not enough evidence` : ''}` : '';
  $('#drPackages').innerHTML = pk.filter((p) => p.idea_id !== b.best).map((p) => packageCard(p, false)).join('');
  $('#drIdeas').innerHTML = arr(b.ideas).length ? `<details${pk.length ? '' : ' open'}><summary>All ${arr(b.ideas).length} ideas, ranked</summary><table class="an-table"><tr><th>#</th><th class="num">Score</th><th>Confidence</th><th>Idea</th><th>Evidence</th></tr>
      ${arr(b.ideas).map((i, k) => `<tr class="${i.eligible ? '' : 'muted'}"><td>${k + 1}</td><td class="num" title="${num(i.coverage)} of 6 dimensions known">${num(i.score)}</td><td>${esc(i.confidence)}</td>
        <td>${esc(i.premise)}${i.why_not ? ` <span class="badge">${esc(i.why_not)}</span>` : ''}<div class="muted small">${esc(i.reason || '')}</div></td><td>${evidenceLinks(i.evidence_ids)}</td></tr>`).join('')}</table></details>` : '';
  $('#drSigTitle').textContent = approvedMode ? 'Breakouts in your niche' : 'New competitor Shorts';
  $('#drSigNote').textContent = approvedMode ? 'vs. each creator\'s comparable Shorts' : 'as YouTube reports them';
  const sig = arr(dir.signals);
  $('#drSignals').innerHTML = sig.length ? sig.map((v) => `<div class="tr-row"><div><div class="t">${/^https:\/\//.test(v.url || '') ? `<a data-link="${esc(v.url)}">${esc(v.title)}</a>` : esc(v.title)}</div>
      <div class="n">${esc(v.channel || '')} · ${num(v.views)} views${approvedMode ? ` · <b>${esc(v.ratio)}×</b> usual · ${v.recent_vph != null ? num(v.recent_vph) + '/h now' : 'no recent interval'} · ${esc(v.age_h)} h old` : ` · as of ${when(v.as_of)}`}</div></div>
      ${approvedMode ? `<span class="badge ${v.status === 'accelerating' ? 'good' : v.status === 'confirmed' ? 'mid' : ''}">${esc(v.status)}</span>` : ''}</div>`).join('')
    : approvedMode ? 'No breakouts yet: they need 8+ comparable Shorts per creator and two counts 3-30 hours apart, so they appear after a few days of scans.' : 'Appears after the first 06:00 scan of your competitors.';
  const comps = arr(dir.competitors).filter((c) => c.status !== 'rejected');
  const nAct = dir.active_competitors || 0;
  $('#drCompN').textContent = nAct < 20 ? `${nAct} active · building watchlist (target 20-50)` : `${nAct} active`;
  $('#drComps').innerHTML = comps.length ? comps.map((c) => `<div class="comp" data-cid="${esc(c.id)}"><div class="grow"><b>${esc(c.title || c.id)}</b> <span class="badge ${c.status === 'accepted' ? 'good' : c.status === 'review' ? 'mid' : ''}">${c.pinned ? 'Pinned · ' : ''}${esc(c.status)}</span>
      <div class="muted small">${c.subs != null ? num(c.subs) + ' subs · ' : ''}${c.sample ? `${num(c.matches)}/${num(c.sample)} Shorts in niche` : 'added by you'}${c.drop_reason ? ' · ' + esc(c.drop_reason) : ''}</div></div>
      ${c.status === 'review' ? '<button class="ghost small" data-cact="accept">Accept</button>' : ''}<button class="ghost small" data-cact="${c.pinned ? 'unpin' : 'pin'}">${c.pinned ? 'Unpin' : 'Pin'}</button><button class="ghost small" data-cact="remove" title="Remove">✕</button></div>`).join('')
    : `No competitors yet. Discovery runs every morning at 06:15 with this channel's searches: ${arr(dir.queries).map((x) => `“${esc(x)}”`).join(', ')}.`;
  const ck = Object.entries(dir.checkins || {}).sort((a, b2) => (b2[1].live || 0) - (a[1].live || 0)).slice(0, 25);
  const cell = (p) => (p ? `${num(p.views)}${p.late ? ` <span class="muted" title="Checked late, at ${esc(p.age_h)} h">*</span>` : ''}` : '<span class="muted">–</span>');
  $('#drResults').innerHTML = ck.length ? `<table class="an-table"><tr><th>Short</th><th class="num">1 h</th><th class="num">24 h</th><th class="num">3 d</th><th class="num">7 d</th><th>7-day report</th><th>Lesson</th></tr>
    ${ck.map(([vid, c]) => { const pt = c.points || {}, pr = (pt.d7 || {}).private || {};
      return `<tr><td><a data-link="https://youtube.com/shorts/${esc(vid)}">${esc(c.title)}</a></td><td class="num">${cell(pt.h1)}</td><td class="num">${cell(pt.h24)}</td><td class="num">${cell(pt.h72)}</td><td class="num">${cell(pt.d7)}</td>
        <td>${pr.status === 'ready' ? `${Math.round(pr.avg_pct || 0)}% viewed · +${num(pr.subs)} subs` : esc(pr.status || '–')}</td><td class="small">${esc((c.review && c.review.lesson) || '')}</td></tr>`; }).join('')}</table><p class="note">* checked late (the PC was off): the real age is used, never backdated.</p>`
    : 'Your published shorts appear here as they reach each check.';
  const pf = dir.profile || {}, ps = dir.preset || {};
  $('#drProfile').innerHTML = `<div class="grid2"><div><b>Niche</b> ${esc(ps.matches || '')}<br><b>Sub-niches</b> ${arr(pf.subniches).map(esc).join(', ') || '–'}<br><b>Audience</b> ${esc(pf.audience || '–')}<br><b>Target length</b> ${arr(ps.band).join('-')} s</div>
    <div><b>Subscribe promise</b> ${esc(pf.subscribe_reason || ps.promise || '')}<br><b>Placement</b> ${esc(ps.placement || '')}<br><b>Winning formats</b> ${arr(pf.winning_formats).map(esc).join(', ') || '–'}<br><b>Weak formats</b> ${arr(pf.weak_formats).map(esc).join(', ') || '–'}</div></div>`;
  renderChat();
}
function renderChat() {
  $('#drChat').innerHTML = arr(dir.chat).map((c) => `<div class="q">${esc(c.q)}</div><div class="a">${esc(c.a)}${arr(c.citations).length ? `<div class="ev">${evidenceLinks(arr(c.citations).map((x) => x.evidence_id))}</div>` : ''}${arr(c.missing_data).length ? `<div class="muted small">Missing: ${arr(c.missing_data).map(esc).join('; ')}</div>` : ''}</div>`).join('') || '<div class="muted small">Ask anything about this channel: what to post next, why a short did better or worse, which competitor is moving.</div>';
  $('#drChat').scrollTop = $('#drChat').scrollHeight;
}
$('#btnDrBrief').onclick = () => task('Director: writing a new brief…', async () => {
  await call('director_brief');
  toast('Brief ready');
  loadDirector();
});
$('#btnDrFind').onclick = () => task('Director: looking for competitors…', async () => {
  const n = await call('director_discover');
  toast(`${n} new competitor(s) qualified`);
  loadDirector();
});
$('#btnDrAdd').onclick = async () => {
  const v = $('#drAdd').value.trim();
  if (!v) return toast('Paste a channel link, @handle or video link', true);
  const c = await call('director_add', { input: v });
  $('#drAdd').value = '';
  toast(`Watching ${c.title || 'that channel'} (pinned)`);
  loadDirector();
};
$('#drComps').onclick = async (e) => {
  const b = e.target.closest('[data-cact]'), row = e.target.closest('[data-cid]');
  if (!b || !row) return;
  await call('director_competitor', { id: row.dataset.cid, action: b.dataset.cact });
  loadDirector();
};
$('#page-director').addEventListener('click', (e) => {
  const b = e.target.closest('[data-dact]'), card = e.target.closest('[data-idea]');
  if (!b || !card) return;
  const publish = b.dataset.dact === 'post';
  task(dir.story ? 'Starting the series…' : `Making the Director's pick${publish ? ' and posting it' : ''}…`, async () => {
    toast(await call('director_make', { idea: card.dataset.idea, publish }));
    loadDirector();
  });
});
const askDirector = () => {
  const q = $('#drQ').value.trim();
  if (!q) return;
  $('#drQ').value = '';
  dir.chat = [...arr(dir.chat), { q, a: '…thinking' }];
  renderChat();
  const chan = settings.active_channel;
  task('Director is answering…', async () => {
    const a = await call('director_ask', { question: q });
    if (settings.active_channel !== chan) return; // switched channel meanwhile: drop the old answer
    dir.chat = [...arr(dir.chat).slice(0, -1), a];
    renderChat();
  });
};
$('#btnDrAsk').onclick = askDirector;
$('#drQ').addEventListener('keydown', (e) => e.key === 'Enter' && askDirector());
$('#drDaily').onchange = (e) => call('director_set', { key: 'daily', value: e.target.checked }).then(loadDirector);
$('#drMake').onchange = (e) => call('director_set', { key: 'auto_make', value: +e.target.value }).then(loadDirector);
$('#drMode').onchange = (e) => call('director_set', { key: 'data_mode', value: e.target.value }).then(loadDirector);
$('#drAutoPub').onchange = (e) => call('set_auto_publish', { on: e.target.checked }).then(() => {
  toast(e.target.checked ? 'Auto-publish on: this channel posts by itself' : 'Auto-publish off: new shorts wait in the Library for you');
  loadDirector();
});
listen('director-changed', () => $('#page-director').classList.contains('active') && loadDirector());

/* ---------- all channels strip (top of every page) ---------- */
// Live totals for every channel side by side (3 quota units per channel, every 15 minutes). Click one to switch to it.
async function loadStrip() {
  const list = await invoke('channels_overview', { full: false }).catch(() => null);
  if (list) drawStrip(arr(list)); // no answer: the row stays as it was rather than vanishing (and the page jumping up)
  return !!list;
}
// Drawn at once from the linked channels (names, numbers to come), so the page does not jump down when YouTube answers.
async function stripFirst() {
  if ($('#chanStrip').children.length) return;
  const r = await invoke('list_channels').catch(() => null);
  if (r && !$('#chanStrip').children.length) drawStrip(arr(r.channels).map((c) => ({ ...c, pending: true, connected: true, selected: c.id === r.active })));
}
function drawStrip(list) {
  if (list.length < 1) return setHTML($('#chanStrip'), '');
  // Keyed by channel: a refresh replaces only a chip whose numbers moved, so the one under the pointer stays put.
  patchList($('#chanStrip'), [...list.map((c) => {
    const st = c.stats || {};
    const stat = (v, k) => `<span><b>${v == null ? '–' : num(v)}</b> ${k}</span>`;
    const flag = !c.connected ? '<em class="need" title="not signed in to YouTube on this computer">not signed in</em>' : (c.error ? '<em class="need" title="' + esc(c.error) + '">needs attention</em>' : c.autorun ? '<em class="on">auto</em>' : '') + `<em data-cd="${esc(c.id)}"></em>`;
    return [c.id, `<button class="chan-chip${c.selected ? ' sel' : ''}" data-ch="${esc(c.id)}" title="${c.selected ? 'The channel you are on' : 'Switch to ' + esc(c.title)}">
      <span class="dot${c.connected && !c.error && !c.pending ? ' ok' : ''}"></span><b class="name" data-chan-name="${esc(c.id)}">${esc(c.title || c.id)}</b>
      ${stat(st.subs, 'subs')}${stat(st.views, 'views')}${stat(st.likes, 'likes')}${flag}</button>`];
  }), ['__check', '<button class="chan-chip more" data-ch="__check" title="Check every channel\'s YouTube login again">Check logins</button>'],
  ['__an', '<button class="chan-chip more" data-ch="__an" title="Retention, 28 and 7-day views per channel">More ›</button>']]);
  tickTimers();
}
/* Channel names and pictures follow YouTube: a channel renamed there is renamed here without a reload, at start, with
   the channel row's refresh and on Check logins (one YouTube call for every channel, 1 quota unit). */
async function syncChannels() {
  const r = await call('sync_channels', {}, { quiet: true }).catch(() => null);
  if (r && r.changed) applyChannels(r);
}
function applyChannels(r) {
  const list = arr(r.channels), name = (c) => c.title || c.id;
  channelNames = Object.fromEntries(list.map((c) => [c.id, name(c)]));
  renderChanSel(list, r.active);
  for (const c of list) {
    $$(`[data-chan-name="${CSS.escape(c.id)}"]`).forEach((el) => setText(el, name(c)));
    const chip = $(`#chanStrip [data-ch="${CSS.escape(c.id)}"]:not(.sel)`);
    if (chip) setAttr(chip, 'title', `Switch to ${name(c)}`);
  }
  const me = list.find((c) => c.id === r.active);
  if (me && info.connected) {
    setText($('#channelName'), name(me));
    setText($('#ytStatus'), `Connected: ${name(me)}`);
  }
  setText($('#drChan'), $('#chanSel').selectedOptions[0]?.textContent || '');
  if (jobs.length) renderJobs();
  window.dispatchEvent(new CustomEvent('aiyt-channels', { detail: list })); // the faceless wizard keeps its list current
}
// Upload countdown per channel: asked for once a minute (local, no YouTube calls), counted down here every second.
const upTimers = new Map(); // channel id -> {at: this device's clock when it can upload again, quota}
const hms = (s) => `${s >= 3600 ? `${Math.floor(s / 3600)}h ` : ''}${s >= 60 ? `${String(Math.floor(s / 60) % 60).padStart(2, '0')}m ` : ''}${String(s % 60).padStart(2, '0')}s`;
const uploadsIn = (left) => (left > 0 ? `Uploads by itself in ${hms(left)}` : 'Uploads by itself at the next check (within 10 minutes)');
function tickTimers() {
  // Only countdowns on screen tick (show() ticks once as a page opens), and only text that changed is written.
  const shown = (el) => !el.closest('.page:not(.active)');
  $$('[data-upcd]').filter(shown).forEach((el) => {
    const t = upTimers.get(el.dataset.upcd);
    setText(el, uploadsIn(t ? Math.ceil((t.at - Date.now()) / 1000) : 0));
  });
  $$('[data-macat]').filter(shown).forEach((el) => setText(el, uploadsIn(Math.ceil((+el.dataset.macat - Date.now()) / 1000))));
  $$('#chanStrip [data-cd]').forEach((el) => {
    const t = upTimers.get(el.dataset.cd);
    if (!t) return;
    const left = Math.ceil((t.at - Date.now()) / 1000);
    if (el.classList.contains('on') !== left <= 0) el.classList.toggle('on', left <= 0);
    setText(el, left > 0 ? `wait ${hms(left)}` : 'can upload');
    setAttr(el, 'title', left > 0 ? `${t.quota ? "YouTube's daily API quota is used up" : "This channel hit YouTube's daily upload limit"}: uploads start again around ${fmt(new Date(t.at))}` : 'No upload limit is known for this channel right now');
  });
}
async function loadTimers() {
  const list = await call('upload_timers', {}, { quiet: true }).catch(() => null);
  for (const c of arr(list)) upTimers.set(c.id, { at: Date.now() + c.left * 1000, quota: c.quota });
  tickTimers();
}
loadTimers();
setInterval(loadTimers, 60 * 1000);
setInterval(tickTimers, 1000);
listen('jobs-changed', loadTimers);
$('#chanStrip').onclick = async (e) => {
  const b = e.target.closest('[data-ch]');
  if (!b) return;
  if (b.dataset.ch === '__an') return show('analytics');
  if (b.dataset.ch === '__check') {
    toast("Checking every channel's YouTube login…");
    await syncChannels();
    if (!(await loadStrip())) return toast("Couldn't check the logins right now: try again in a minute", true);
    // em.need = a failed login check (the upload countdown's em has a title too, but is no login problem).
    const bad = document.querySelectorAll('#chanStrip [data-ch] em.need').length;
    return toast(bad ? `${bad} channel${bad > 1 ? 's need' : ' needs'} signing in again: click it in this row` : 'Every channel is signed in');
  }
  const flagged = b.querySelector('em.need');
  if (flagged) {
    const title = b.querySelector('.name').textContent;
    if (!confirm(`${title} is signed out of YouTube (${flagged.title}).\n\nSign in again now? On Google's screen, choose ${title} (the channel, not just your Google account).`)) return;
    toast(`Finish signing in to ${title} in your browser…`);
    try {
      const name = await call('yt_connect');
      toast(name === title ? `${title} is signed in again` : `You signed in to ${name}, not ${title}. Click ${title} again and pick it on Google's screen`, name !== title);
    } catch {}
    return location.reload();
  }
  if (b.classList.contains('sel')) return;
  await call('switch_channel', { id: b.dataset.ch });
  location.reload();
};
const refreshStrip = () => stripFirst().then(syncChannels).then(loadStrip);
refreshStrip();
setInterval(refreshStrip, 15 * 60 * 1000);

/* ---------- all channels at a glance ---------- */
async function loadAll() {
  const list = arr(await call('channels_overview', {}, { quiet: true }).catch(() => null));
  if (!list.length) return ($('#allBody').textContent = 'Link a channel in Settings to see its numbers here.');
  const now = Date.now() / 1000;
  const cell = (v, f = num) => (v == null || v === '' ? '<span class="muted">–</span>' : f(v));
  $('#allBody').innerHTML = `<div class="tablewrap"><table class="an-table all-table"><tr><th>Channel</th><th class="num">Subs</th><th class="num">Views</th><th class="num">Likes</th>
      <th class="num" title="Views in the last 28 days (YouTube Analytics, about 2 days behind)">28d views</th><th class="num" title="Views in the last 7 days">7d views</th>
      <th class="num" title="Average % of each short watched, last 28 days">Retention</th><th class="num" title="Subscribers gained minus lost, last 28 days">Subs 28d</th>
      <th class="num" title="Uploads in the last 24 hours (YouTube's daily limit for this channel)">Uploads</th><th>Status</th></tr>
    ${list.map((c) => {
      const st = c.stats || {}, d28 = st.d28 || {}, d7 = st.d7 || {};
      const net = d28.subscribersGained == null ? null : (d28.subscribersGained || 0) - (d28.subscribersLost || 0);
      const status = !c.connected ? '<span class="badge">not linked</span>'
        : c.error ? `<span class="badge failed" title="${esc(c.error)}">needs attention</span>`
        : c.blocked_until > now ? `<span class="badge" title="YouTube's daily upload limit is used up; uploads resume ${esc(fmt(new Date(c.blocked_until * 1000)))}">until ${esc(new Date(c.blocked_until * 1000).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }))}</span>`
        : c.autorun ? '<span class="badge good">auto</span>' : '';
      return `<tr class="${c.selected ? 'sel' : ''}" data-ch="${esc(c.id)}" title="${c.selected ? 'The channel you are on' : 'Click to switch to this channel'}">
        <td><b>${esc(c.title || c.id)}</b>${c.story ? ' <span class="muted small">stories</span>' : ''}</td>
        <td class="num">${cell(st.subs)}</td><td class="num">${cell(st.views)}</td><td class="num">${cell(st.likes)}</td>
        <td class="num">${cell(d28.views)}</td><td class="num">${cell(d7.views)}</td>
        <td class="num">${cell(d28.averageViewPercentage, (v) => `${Math.round(v)}%`)}</td>
        <td class="num">${cell(net, (v) => (v > 0 ? '+' : '') + num(v))}</td>
        <td class="num">${num(c.today)}${c.cap ? ` / ${num(c.cap)}` : ''}</td><td>${status}</td></tr>`;
    }).join('')}</table></div>
    ${list.some((c) => c.stats && c.stats.analytics_error) ? '<p class="note">Some channels have no 28-day numbers yet: reconnect them in Settings to allow YouTube Analytics.</p>' : ''}`;
}
$('#btnAll').onclick = () => loadAll().then(() => toast('Channels refreshed'));
$('#allBody').onclick = async (e) => {
  const tr = e.target.closest('[data-ch]');
  if (!tr || tr.classList.contains('sel')) return;
  await call('switch_channel', { id: tr.dataset.ch });
  location.reload();
};

/* ---------- smart picks (a short is blowing up → follow-up) ---------- */
async function loadSmartPicks() {
  const picks = arr(await call('smart_picks', {}, { quiet: true }).catch(() => []));
  // One slim line per pick; the reasons are in the tooltip.
  const html = picks.length
    ? `<div class="picks">${picks.slice(0, 3).map((p, i) => {
        const why = p.kind === 'starter' ? `Launch idea for your new channel. ${p.why || ''}`
          : `Your short “${p.video_title}” is taking off: ${num(p.rate)} views/hour (${p.ratio}× your normal)${p.retention != null ? `, ${Math.round(p.retention)}% viewed` : ''}, ${num(p.comments)} comments. ${p.why || ''}`;
        return `<div class="pick" title="${esc(why)}"><span class="grow ellip"><b>${esc(p.topic)}</b>
          <span class="muted small">${p.kind === 'starter' ? 'launch idea' : `follow-up to “${esc(p.video_title)}” · ${esc(p.ratio)}× normal`}</span></span>
          <button class="small primary" data-make="${i}">Make</button><button class="ghost small" data-dismiss="${i}" title="Dismiss">✕</button></div>`;
      }).join('')}</div>`
    : '';
  $$('.smartBox').forEach((box) => {
    box.innerHTML = html;
    $$('[data-make]', box).forEach((b) => (b.onclick = () => {
      const p = picks[b.dataset.make];
      // Dismiss first so the pick leaves the list while the short waits in the queue.
      call('dismiss_pick', { videoId: p.video_id }).then(loadSmartPicks).catch(() => {});
      toast('Added to the queue');
      task(`Making the follow-up to “${p.video_title || p.topic}”…`, async () => {
        await call('generate', { topics: [p.topic], tags: [] });
        toast('Follow-up ready. Review it in the Library, then publish.');
      });
    }));
    $$('[data-dismiss]', box).forEach((b) => (b.onclick = async () => {
      await call('dismiss_pick', { videoId: picks[b.dataset.dismiss].video_id });
      loadSmartPicks();
    }));
  });
  $('nav [data-page="create"]').classList.toggle('hot', picks.length > 0);
}
listen('smart-pick', () => {
  loadSmartPicks();
  toast('One of your shorts is blowing up. A follow-up pick is waiting on the Create page.');
});

/* ---------- News: every channel ---------- */
let news = null, newsHtml = '';
const newsMaking = new Set();
const NEWS_ICON = { views: '', likes: '', comments: '', milestone: '' };
const DID = { live: ['Live', 'good'], uploaded: ['Uploaded', 'good'], scheduled: ['Scheduled', 'mid'], making: ['Making', 'generating'], ready: ['Ready', 'draft'], held: ['Needs your OK', 'mid'], waiting: ['Waiting to upload', 'mid'], failed: ['Failed', 'bad'] };
const ago = (t) => {
  const m = Math.max(0, Math.round((Date.now() / 1000 - t) / 60));
  return m < 1 ? 'just now' : m < 60 ? `${m} min ago` : m < 1440 ? `${Math.floor(m / 60)} h ago` : `${Math.floor(m / 1440)} d ago`;
};
async function loadNews() {
  const r = await call('news_list', {}, { quiet: true }).catch(() => null);
  if (!r) return;
  news = r;
  const unread = arr(r.events).filter((e) => !e.seen && e.status !== 'dismissed').length;
  $('#newsUnread').textContent = unread > 99 ? '99+' : unread;
  $('#newsUnread').classList.toggle('hidden', !unread);
  renderNews();
}
function renderNews() {
  const chans = arr(news.channels), title = (id) => (chans.find((c) => c.id === id) || {}).title || '';
  const top = [...chans].sort((a, b) => (b.views_24h || 0) - (a.views_24h || 0))[0];
  $('#newsChannels').innerHTML = chans.map((c) => `<div class="card news-chan">
      <div class="row between"><b class="ellip">${esc(c.title || c.id)}</b>${top === c && c.views_24h > 0 ? '<span class="badge good" title="Most new views in the last day">strongest</span>' : ''}</div>
      <div class="big">+${num(c.views_24h)}</div><div class="muted small">views in the last day</div>
      <div class="meter" title="Subscribers: 1,000 are needed for the Partner Program"><i style="width:${Math.min(100, (c.subs || 0) / 10)}%"></i></div>
      <div class="small muted">${c.subs == null ? 'no numbers yet' : `${num(c.subs)} of 1,000 subscribers${c.subs_week ? ` · ${c.subs_week > 0 ? '+' : ''}${num(c.subs_week)} this week` : ''}`}</div></div>`).join('');
  const events = arr(news.events).filter((e) => e.status !== 'dismissed');
  const html = events.length ? events.map((e) => {
    const p = e.video && news.plans && news.plans[e.video.id], story = (chans.find((c) => c.id === e.channel) || {}).story;
    const making = e.status === 'making' || newsMaking.has(e.id);
    return `<div class="card news-ev${e.seen ? '' : ' new'}" data-news="${esc(e.id)}"><div class="grow">
      <div class="row between"><b>${esc(e.title)}</b><span class="small muted">${esc(title(e.channel) || e.channel_title)} · ${ago(e.t)}</span></div>
      <div class="small">${esc(e.text)}</div>
      <div class="small muted" data-voice-news="${esc(e.channel)}"></div>
      ${e.video && p && e.status === 'new' ? `<div class="small news-plan"><b>Next:</b> ${esc(p.topic)}${p.formula ? ` <span class="muted">· formula: ${esc(p.formula)}</span>` : ''}</div>` : ''}
      <div class="row wrap" style="margin-top:8px">${!e.video ? '' : e.status === 'made' ? '<span class="badge good">video made</span>' : making ? '<span class="badge generating">being made…</span>'
        : `<span class="small">Make a video from this formula?</span>${story ? '' : '<button class="small primary" data-nmake="app">In the app</button>'}<button class="small${story ? ' primary' : ''}" data-nmake="flow">With Google Flow</button>`}
        ${e.video ? `<button class="ghost small" data-link="https://youtube.com/shorts/${esc(e.video.id)}">Watch</button>` : ''}
        ${making ? '' : '<button class="ghost small" data-ndrop title="Remove from the list">Dismiss</button>'}</div></div></div>`;
  }).join('') : '<div class="card muted">Nothing unusual yet. When a video gets far more views, likes or comments than its channel normally does, it shows up here and you get a notification.</div>';
  if (html !== newsHtml) $('#newsEvents').innerHTML = newsHtml = html;
  renderVoices();
  const did = arr(news.activity);
  $('#newsActivity').innerHTML = did.length ? did.map((a) => {
    const [word, cls] = DID[a.kind] || [a.kind, ''];
    const note = a.kind === 'scheduled' && a.note ? `goes live ${fmt(new Date(a.note))}` : a.note;
    return `<div class="news-row"><span class="badge ${cls}">${esc(word)}</span><span class="grow"><b>${esc(a.title)}</b>${note ? ` <span class="small muted">${esc(note)}</span>` : ''}</span><span class="small muted">${esc(title(a.channel))} · ${ago(a.t)}</span></div>`;
  }).join('') : '<span class="muted">Nothing in the last 3 days.</span>';
}
async function openNews() {
  await loadNews();
  const newest = Math.max(0, ...arr(news && news.events).map((e) => e.t));
  if (newest) call('news_seen', { until: newest }, { quiet: true }).catch(() => {});
  $('#newsUnread').classList.add('hidden');
  const m = await call('mission_get', {}, { quiet: true }).catch(() => null);
  if (!m || $('#goalCard').contains(document.activeElement)) return; // never over what you are typing
  $('#goalText').value = m.goal;
  $('#goalChannel').value = m.channel;
  $('#goalTitle').textContent = m.title ? `(${m.title})` : '';
}
$('#newsRefresh').onclick = () => task('Checking every channel…', async () => {
  const n = await call('news_check');
  await openNews();
  if (!n) toast('Nothing new');
});
$('#goalSave').onclick = async () => {
  await call('mission_set', { goal: $('#goalText').value, channel: $('#goalChannel').value });
  document.activeElement?.blur();
  toast('Saved: every AI works to this from now on');
  openNews();
};
$('#newsEvents').onclick = async (e) => {
  const card = e.target.closest('[data-news]'), id = card && card.dataset.news;
  if (!id) return;
  if (e.target.closest('[data-ndrop]')) {
    await call('news_dismiss', { id });
    return loadNews();
  }
  const make = e.target.closest('[data-nmake]');
  if (!make || newsMaking.has(id)) return;
  const how = make.dataset.nmake, ev = arr(news.events).find((x) => x.id === id);
  newsMaking.add(id);
  renderNews();
  try {
    await task(how === 'flow' ? 'Writing a Flow script on that formula…' : 'Making a video on that formula…', async () => {
      await call('news_make', { id, how, clips: 3 });
      if (how === 'app') return toast('Done: it is in the Library of that channel');
      if (ev && ev.channel === $('#chanSel').value) show('flow');
      toast(`Prompts ready on the Flow page${ev ? ` of ${(arr(news.channels).find((c) => c.id === ev.channel) || {}).title || 'that channel'}` : ''}`);
    });
  } finally {
    newsMaking.delete(id);
    loadNews();
  }
};
listen('news', (e) => {
  const list = arr(e.payload);
  for (const n of list.slice(0, 3)) {
    toast(n.title);
    call('notify', { title: n.title, body: `${n.channel_title}: ${n.text}${n.video ? ' Make a video from this formula? Open News.' : ''}` }, { quiet: true }).catch(() => {});
  }
  $('#page-news').classList.contains('active') ? openNews() : loadNews();
});
listen('jobs-changed', () => $('#page-news').classList.contains('active') && loadNews());
loadNews();

/* ---------- trends: hot in your niche ---------- */
function renderNiche() {
  const list = arr(trendData.niche_videos);
  $('#trNicheQ').textContent = trendData.niche ? `“${trendData.niche}”, top Shorts this month` : '';
  $('#trNiche').innerHTML = list.length
    ? list.slice(0, 12).map((v) => `<div class="tr-row"><div><div class="t"><a data-link="${esc(v.url)}">${esc(v.title)}</a></div><div class="n">${esc(v.channel)} · ${num(v.views)} views</div></div>
        <div class="acts"><button data-act="why" data-url="${esc(v.url)}">Why it works</button></div></div>`).join('')
    : `<span class="muted small">${info.connected ? 'Nothing found for your niche yet.' : 'Connect YouTube to see what is hot in your niche.'}</span>`;
}
$('#trNiche').onclick = (e) => $('#trYoutube').onclick(e);

/* ---------- daily automation ---------- */
let autoPlan = null;
const dayNum = (dateStr) => {
  const [y, m, d] = dateStr.split('-').map(Number);
  return Math.floor(Date.UTC(y, m - 1, d) / 864e5);
};
const dayStr = (n) => new Date(n * 864e5).toISOString().slice(0, 10);
function renderAutoTimes() {
  const n = Math.max(1, Math.min(10, +$('#auPer').value || 1));
  const t = arr(autoPlan.times);
  $('#auTimes').innerHTML = Array.from({ length: n }, (_, i) => `<input type="time" class="w90" style="width:120px" data-i="${i}" value="${esc(t[i] || '')}">`).join('');
  $$('#auTimes input').forEach((el) => (el.onchange = saveAuto));
}
async function loadAuto() {
  const r = await call('auto_status', {}, { quiet: true }).catch(() => null);
  if (!r) return;
  autoPlan = r.plan;
  $('#auOn').checked = autoPlan.enabled;
  $('#auPer').value = autoPlan.per_day;
  $('#auDays').value = autoPlan.days;
  $('#auStart').value = autoPlan.start_day ? dayStr(autoPlan.start_day) : toLocalInput(new Date()).slice(0, 10);
  $('#auMake').value = autoPlan.make_at;
  renderAutoTimes();
  const last = arr(r.history)[0];
  $('#auStatus').textContent = !autoPlan.enabled
    ? 'Off'
    : r.days_left <= 0
      ? 'Plan finished. Pick a new start date to run again.'
      : r.day_of_plan < 1
        ? `Starts ${dayStr(autoPlan.start_day)} at ${autoPlan.make_at}`
        : `Day ${r.day_of_plan} of ${autoPlan.days} · ${r.done_today ? 'today’s batch is done' : `today’s batch starts at ${autoPlan.make_at}`}${last ? ` · last run: ${last.made} made, ${last.uploaded} published${last.note ? ` (${last.note})` : ''}` : ''}`;
}
async function saveAuto() {
  const times = $$('#auTimes input').map((el) => el.value).filter(Boolean);
  settings.auto = {
    enabled: $('#auOn').checked, per_day: Math.max(1, Math.min(10, +$('#auPer').value || 1)), days: Math.max(1, +$('#auDays').value || 1),
    start_day: dayNum($('#auStart').value || toLocalInput(new Date()).slice(0, 10)), times, make_at: $('#auMake').value || '08:00',
    tz_offset_min: new Date().getTimezoneOffset(),
  };
  if (settings.auto.enabled && !info.connected) {
    $('#auOn').checked = settings.auto.enabled = false;
    toast('Connect YouTube in Settings first', true);
  }
  await flushSave();
  loadAuto();
  ensureCtaOption();
}
['#auOn', '#auDays', '#auStart', '#auMake'].forEach((s) => ($(s).onchange = saveAuto));
$('#auPer').onchange = () => {
  autoPlan.times = $$('#auTimes input').map((el) => el.value);
  renderAutoTimes();
  saveAuto();
};
$('#btnAutoNow').onclick = () => {
  if (!info.connected) return toast('Connect YouTube in Settings first', true);
  task('Running today’s automation batch…', async () => {
    await call('auto_run_now');
    loadAuto();
  ensureCtaOption();
  });
};
listen('auto-changed', () => loadAuto());

/* ---------- Google Flow shorts ---------- */
let flowJobs = [], flowHtml = '';
const flowNames = new Map(); // short id -> file names you picked, one per clip
let vf = { models: [], credits: null, known: [], waiting: [] };
const flowPrefs = new Map(); // short id -> {sound, post}: your choices survive a redraw
const upNames = new Map(); // short id -> the video's file name
const flowBusy = new Map(); // short id -> what its card says while clips are sent or the short is made
function renderFlow() {
  const html = flowJobs.length ? flowJobs.map((j) => {
    const names = flowNames.get(j.id) || [], pref = flowPrefs.get(j.id) || { sound: 'flow', post: false };
    const making = flowBusy.has(j.id) || ['generating', 'queued'].includes(j.status), n = arr(j.scenes).length, have = arr(j.have);
    const badge = making ? flowBusy.get(j.id) || j.stage || 'making…' : j.status === 'failed' ? 'failed' : j.subs ? `your video · ${n} file${n > 1 ? 's' : ''}` : j.approved === false ? 'needs your approval' : `needs ${n} clip${n > 1 ? 's' : ''}`;
    return `<div class="card" data-flow="${esc(j.id)}">
      <div class="row between"><h3 style="margin:0">${esc(j.title)}</h3><span class="badge ${j.status === 'failed' ? 'failed' : 'flow'}">${esc(badge)}</span></div>
      ${j.status === 'failed' ? `<p class="note err">${esc(j.error)}</p>` : ''}
      ${arr(j.issues).length ? `<details class="card-issues"><summary><span class="badge mid">${arr(j.issues).length} pre-flight note(s)</span></summary>${issueList(j.issues)}</details>` : ''}
      ${j.approved === false ? `<div class="row wrap vf-approve"><span><b>${n * (j.per_clip || 0)} credits</b> estimated (${n} × ${j.per_clip || 0}, ${esc(modelName(j.model))}). Read the lines below, then approve. Nothing is spent by approving: you press Generate in Flow.</span><button class="primary" data-fapprove>Approve ${n * (j.per_clip || 0)} credits</button></div>`
        : j.subs ? '' : '<div class="row wrap" style="margin:8px 0"><button data-fcopyall title="One message for the Flow Agent: it makes every clip">Copy all for the Flow Agent</button></div>'}
      <div class="row wrap" style="margin:8px 0"><button data-fadd="0" ${making || j.approved === false ? 'disabled' : ''}>${n > 1 ? `Add all ${n} ${j.subs ? 'videos' : 'clips'}…` : 'Add the video…'}</button>
        <span class="small muted">${have.slice(0, n).filter(Boolean).length} of ${n} on your PC${n > 1 && !j.subs ? ' · any order: the app sorts them by what is said' : ''}</span></div>
      ${arr(j.scenes).map((c, i) => `<div class="fl-scene"><div class="row between wrap"><b>${j.subs ? 'Video' : 'Clip'} ${i + 1} of ${n}</b><div class="row wrap">
          ${c.prompt && j.approved !== false ? `<button class="ghost small" data-fcopy="${i}">Copy prompt</button>` : ''}
          <span class="small muted">${have[i] ? `Added: ${esc(names[i] || 'file')}` : 'not added yet'}</span>
          <button class="ghost small" data-fadd="${i}" data-fone ${making || j.approved === false ? 'disabled' : ''}>${have[i] ? 'Replace…' : 'Add…'}</button></div></div>
        ${c.line ? `<div class="small">“${esc(c.line)}”</div><pre>${esc(c.prompt)}</pre>` : ''}</div>`).join('')}
      <div class="row wrap" style="margin-top:12px">
        ${j.subs ? '' : `<select data-fsound aria-label="Voice"><option value="flow" ${pref.sound === 'flow' ? 'selected' : ''}>Voice from the Flow clips</option><option value="voice" ${pref.sound === 'voice' ? 'selected' : ''}>The app's voice over the clips</option></select>`}
        <label class="row"><input type="checkbox" data-fpost ${pref.post ? 'checked' : ''} /> <span>Schedule it on YouTube when ready</span></label>
        <button class="primary" data-fmake ${making || j.approved === false ? 'disabled' : ''}>${j.subs ? 'Add to Library' : 'Make the short'}</button>
        <button class="danger" data-fdel>${isArmed(j.id) ? 'Sure?' : 'Delete'}</button></div></div>`;
  }).join('') : '<div class="card muted">No Flow shorts waiting on this channel. Write one above.</div>';
  if (html !== flowHtml) $('#flList').innerHTML = flowHtml = html; // untouched when nothing changed, so an open menu stays open
}
async function loadFlow() {
  const r = await call('flow_list', {}, { quiet: true }).catch(() => null);
  if (!r) return;
  flowJobs = arr(r);
  renderFlow();
}
function flowSay(id, text) {
  text ? flowBusy.set(id, text) : flowBusy.delete(id);
  renderFlow();
  $('#subsSay').textContent = [...flowBusy].map(([k, v]) => `${upNames.get(k) || 'Short'}: ${v}`).join(' · ');
}
listen('jobs-changed', () => $('#page-flow').classList.contains('active') && (loadFlow(), loadFactory()));
$('#btnFlow').onclick = () => $('#vfProvider').value === 'local' ? makeLocal() : task('Flow: writing a script and prompts…', async () => {
  await call('flow_plan', { topic: $('#flTopic').value.trim(), clips: +$('#flClips').value, model: $('#vfModel').value });
  $('#flTopic').value = '';
  await loadFlow();
  toast('Script and prompts ready: approve the credits below');
});
/** One file window for the whole page: the list may be redrawn while it is open and nothing you pick is lost. */
let flowPicked = null;
function pickVideos(many, then) {
  const el = $('#flPick');
  flowPicked = then;
  el.multiple = many;
  el.value = '';
  el.click();
}
$('#flPick').onchange = (e) => {
  const files = [...e.target.files], then = flowPicked;
  flowPicked = null;
  if (files.length && then) then(files);
};
const gone = new Set(); // shorts you deleted here: what is still running for them stops quietly
const sending = new Map(); // short id -> the piece on its way
/** One piece. No answer within a minute: it is tried again (the PC knows when it already has it). */
async function sendPiece(id, args, quiet) {
  for (let attempt = 0; ; attempt++) {
    if (gone.has(id)) throw 'deleted';
    const ctl = new AbortController(), slow = setTimeout(() => ctl.abort(), 60000);
    sending.set(id, ctl);
    try {
      return await invoke('flow_chunk', args, ctl.signal);
    } catch (e) {
      if (gone.has(id)) throw 'deleted';
      if (attempt < 3 && String(e).startsWith("Can't reach the PC")) continue;
      if (!quiet) toast(String(e), true);
      throw e;
    } finally {
      clearTimeout(slow);
      sending.delete(id);
    }
  }
}
/** Sends a clip to the app in 1 MB pieces (the same way from this PC and from a remote screen). */
async function sendClip(id, n, file, say) {
  const STEP = 1 << 20;
  for (let at = 0; at < file.size; at += STEP) {
    const bytes = new Uint8Array(await file.slice(at, at + STEP).arrayBuffer());
    let bin = '';
    for (let k = 0; k < bytes.length; k += 0x8000) bin += String.fromCharCode(...bytes.subarray(k, k + 0x8000));
    await sendPiece(id, { id, n, offset: at, data: btoa(bin), last: at + STEP >= file.size });
    say(Math.min(100, Math.round((100 * (at + STEP)) / file.size)));
  }
}
/** Sends files as clips `from`+1, +2 … of a short. They are on the PC as soon as this ends: a refresh loses nothing. */
async function sendClips(id, from, files) {
  const names = flowNames.get(id) || [];
  flowNames.set(id, names);
  for (const [k, file] of files.entries()) {
    const n = from + k + 1;
    flowSay(id, `adding ${n}…`);
    await sendClip(id, n, file, (p) => flowSay(id, `adding ${n}: ${p}%`));
    names[n - 1] = file.name;
    await loadFlow();
  }
}
async function makeFlow(id, clips, sound, post) {
  flowSay(id, 'making…');
  if (gone.has(id)) throw 'deleted';
  await call('flow_make', { id, clips, sound, post }, { quiet: true }).catch((e) => {
    if (!gone.has(id) && !/cancelled/.test(String(e))) toast(String(e), true);
    throw gone.has(id) ? 'deleted' : e;
  });
  toast(post ? 'Short made: see the Library and Published' : 'Short ready in the Library');
}
/** Runs `fn` for a short with its card locked; the other shorts stay usable. */
async function withFlow(id, label, fn) {
  if (flowBusy.has(id)) return;
  document.activeElement?.blur(); // task() ties a run to the focused button: one button may start several shorts
  flowSay(id, 'starting…');
  try {
    return await task(label, async () => (await fn(), true));
  } finally {
    flowSay(id, '');
    loadFlow();
    loadJobs();
  }
}
$('#flList').addEventListener('change', (e) => {
  const card = e.target.closest('[data-flow]');
  if (card && e.target.closest('[data-fsound], [data-fpost]')) flowPrefs.set(card.dataset.flow, { sound: card.querySelector('[data-fsound]')?.value || 'flow', post: card.querySelector('[data-fpost]').checked });
});
$('#flList').addEventListener('click', async (e) => {
  const card = e.target.closest('[data-flow]');
  const j = card && flowJobs.find((x) => x.id === card.dataset.flow);
  if (!j) return;
  const n = arr(j.scenes).length;
  const ok = e.target.closest('[data-fapprove]');
  if (ok) {
    ok.disabled = true;
    await call('flow_approve', { id: j.id, tzOffsetMin: new Date().getTimezoneOffset() }).then(() => toast('Approved: copy the prompts into Flow')).catch(() => (ok.disabled = false));
    loadFlow();
    return loadFactory();
  }
  if (e.target.closest('[data-fcopyall]')) {
    const text = `Make ${n} separate vertical (9:16) videos of 8 seconds with ${modelName(j.model)}. One video for each prompt below, exactly as written, one variation each. Show me the credits and ask before you generate.\n\n` + arr(j.scenes).map((c, i) => `VIDEO ${i + 1}:\n${c.prompt}`).join('\n\n');
    return navigator.clipboard.writeText(text).then(() => toast('Copied: paste it to the Flow Agent'));
  }
  const copy = e.target.closest('[data-fcopy]');
  if (copy) return navigator.clipboard.writeText(arr(j.scenes)[+copy.dataset.fcopy].prompt).then(() => toast(`Prompt ${+copy.dataset.fcopy + 1} copied`));
  const add = e.target.closest('[data-fadd]');
  if (add) {
    const from = +add.dataset.fadd, room = 'fone' in add.dataset ? 1 : n;
    return pickVideos(room > 1, (files) => {
      if (files.length > room) return toast(`This short takes ${room} video${room > 1 ? 's' : ''}; you picked ${files.length}`, true);
      withFlow(j.id, 'Adding clips…', () => sendClips(j.id, from, files));
    });
  }
  const del = e.target.closest('[data-fdel]');
  if (del) {
    return removeJob(j.id, renderFlow);
  }
  if (!e.target.closest('[data-fmake]') || flowBusy.has(j.id)) return;
  const missing = Array.from({ length: n }, (_, i) => i).filter((i) => !arr(j.have)[i]);
  if (missing.length) return toast(`Add ${j.subs ? 'video' : 'clip'} ${missing.map((i) => i + 1).join(', ')} first`, true);
  const sound = card.querySelector('[data-fsound]')?.value || 'flow', post = card.querySelector('[data-fpost]').checked;
  withFlow(j.id, j.subs ? 'Making your short…' : 'Making a Flow short…', () => makeFlow(j.id, n, sound, post));
});

/* ---------- Video Factory: models, credits, clips from Downloads ---------- */
const modelName = (id) => (vf.models.find((m) => m.id === id) || {}).name || id || 'the model you chose';
function renderFactory() {
  const c = vf.credits, flow = $('#vfProvider').value === 'flow', m = vf.models.find((x) => x.id === $('#vfModel').value), n = +$('#flClips').value;
  $('#vfModelBox').classList.toggle('hidden', !flow);
  $('#vfOpen').classList.toggle('hidden', !flow);
  $('#vfCredits').classList.toggle('hidden', !flow || !c);
  $('#vfImport').classList.toggle('hidden', !flow);
  $('#btnFlow').textContent = flow ? 'Write script and prompts' : 'Make the short';
  $('#vfCost').textContent = flow ? (m ? `up to about ${n * m.per_clip_8s} credits (estimate)` : '') : 'no Flow credits';
  $('#vfNote').textContent = !flow ? 'Made completely by the app and left in the Library for you.' : !vf.models.length ? 'The computer that runs your channels needs the new version first.'
    : `${m && m.use ? `${m.name}: ${m.use}. ` : ''}Writing costs no credits. You approve each short, then press Generate in Flow (vertical, 8 seconds). Google offers no way for an app to do that part on your plan.`;
  if (!c) return;
  const v = c.verified, l = c.limits;
  $('#vfSum').textContent = `${num(c.today)}${l.daily ? ` of ${num(l.daily)}` : ''} today · ${num(c.month)}${l.monthly ? ` of ${num(l.monthly)}` : ''} in 30 days (counted by this app) · ${v ? `you read ${v.credits} ${ago(v.t)}, about ${v.estimated_now} left (estimate)` : 'balance in Flow not entered'}`;
  for (const k of ['batch', 'daily', 'monthly']) if (document.activeElement !== $(`#vfL-${k}`)) $(`#vfL-${k}`).value = l[k];
  $('#vfLog').innerHTML = arr(c.log).slice(0, 12).map((e) => `<div class="row between"><span>${esc({ reserved: 'set aside', spent: 'used', released: 'given back' }[e.kind] || e.kind)} <b>${esc(e.credits)}</b> <span class="muted">${esc(e.job)}</span></span><span class="muted">${ago(e.t)}</span></div>`).join('') || '<span class="muted">No credits counted yet.</span>';
}
async function loadFactory() {
  const r = await call('factory_status', { tzOffsetMin: new Date().getTimezoneOffset() }, { quiet: true }).catch(() => null);
  if (r) {
    vf = { models: arr(r.models), credits: r.credits, known: arr(r.known), waiting: arr(r.waiting) };
    const was = $('#vfModel').value;
    $('#vfModel').innerHTML = vf.models.map((m) => `<option value="${esc(m.id)}">${esc(m.name)} · ${esc(m.per_clip_8s)} a clip</option>`).join('');
    if (vf.models.some((m) => m.id === was)) $('#vfModel').value = was;
  }
  $('#btnFlow').disabled = $('#vfProvider').value === 'flow' && !vf.models.length;
  renderFactory();
}
['#vfProvider', '#vfModel', '#flClips'].forEach((k) => ($(k).onchange = () => {
  $('#btnFlow').disabled = $('#vfProvider').value === 'flow' && !vf.models.length;
  renderFactory();
}));
function makeLocal() {
  const topic = $('#flTopic').value.trim();
  if (!topic) return toast('Type a topic first', true);
  return task('Making a short…', async () => {
    await call('generate', { topics: [topic], tags: [] });
    $('#flTopic').value = '';
    toast('Ready in the Library');
  });
}
$('#vfBalSave').onclick = async () => {
  if ($('#vfBal').value === '') return;
  await call('factory_balance', { credits: Math.max(0, Math.round(+$('#vfBal').value)) });
  $('#vfBal').value = '';
  loadFactory();
};
$('#vfLSave').onclick = async () => {
  const n = (k) => Math.max(0, Math.round(+$(`#vfL-${k}`).value || 0));
  await call('factory_limits', { daily: n('daily'), monthly: n('monthly'), batch: n('batch') });
  toast('Limits saved');
  loadFactory();
};
// Clips you download from Flow. One short waiting: they go in by themselves, oldest first (the app sorts them by what is
// said when it makes the short). Several waiting: you say which short each belongs to.
let found = [], importing = false;
const ignored = new Set();
$('#vfAuto').checked = localStorage.getItem('aiyt-vf-auto') === '1';
$('#vfAuto').onchange = (e) => {
  localStorage.setItem('aiyt-vf-auto', e.target.checked ? '1' : '0');
  lookForClips();
};
const waiting = () => vf.waiting.filter((j) => !flowBusy.has(j.id) && !gone.has(j.id)); // every channel's
async function importClip(f, j) {
  const slot = arr(j.have).slice(0, arr(j.scenes).length).findIndex((x) => !x) + 1;
  if (!slot || flowBusy.has(j.id)) return false;
  flowSay(j.id, `bringing in clip ${slot}…`);
  try {
    for (let at = 0; at < f.size; at += 1 << 20) {
      const data = await tauriInvoke('downloads_read', { name: f.name, offset: at });
      await sendPiece(j.id, { id: j.id, n: slot, offset: at, data, last: at + (1 << 20) >= f.size, auto: true }, true);
    }
    const names = flowNames.get(j.id) || [];
    names[slot - 1] = f.name;
    flowNames.set(j.id, names);
    vf.known.push(f.sha);
    toast(`“${f.name}” is clip ${slot} of “${j.title}”`);
    return true;
  } catch (e) {
    if (e !== 'deleted') toast(`“${f.name}” was not used: ${e}`, true);
    return false;
  } finally {
    ignored.add(f.sha); // never tried again by itself
    flowSay(j.id, '');
    await loadFlow();
    await loadFactory();
  }
}
function renderFound() {
  const w = waiting();
  setText($('#vfImportSay'), !$('#vfAuto').checked ? 'off' : !w.length ? 'no approved short is waiting for clips' : `watching Downloads for ${w.length === 1 ? `“${w[0].title}”` : `${w.length} shorts`}`);
  const html = w.length < 2 ? '' : found.map((f, i) => `<div class="row between wrap fl-scene"><span class="small">${esc(f.name)}</span><div class="row wrap">${w.map((j) => `<button class="small" data-vfput="${i}" data-vfjob="${esc(j.id)}">${esc(j.title)}</button>`).join('')}<button class="ghost small" data-vfskip="${i}" aria-label="Ignore ${esc(f.name)}">✕</button></div></div>`).join('');
  setHTML($('#vfFound'), html);
}
async function lookForClips() {
  if (!importing && $('#vfAuto').checked) await loadFactory();
  const w = waiting();
  if (importing || !$('#vfAuto').checked || !w.length) return renderFound();
  importing = true;
  try {
    const since = Math.min(...w.map((j) => j.approved_at)) - 60; // two computers' clocks may differ a little
    found = arr(await tauriInvoke('downloads_scan', { since })).filter((f) => !vf.known.includes(f.sha) && !ignored.has(f.sha));
    if (w.length === 1 && found.length) {
      if (await importClip(found[0], w[0])) found = found.slice(1);
      const left = waiting().some((j) => j.id === w[0].id);
      if (!left) toast(`All clips are in: press “Make the short” on “${w[0].title}”`);
    }
    renderFound();
  } catch (e) {
    $('#vfImportSay').textContent = `Downloads could not be read: ${e}`;
  } finally {
    importing = false;
  }
}
$('#vfFound').onclick = async (e) => {
  const put = e.target.closest('[data-vfput]'), skip = e.target.closest('[data-vfskip]');
  const f = found[+(put || skip)?.dataset[put ? 'vfput' : 'vfskip']];
  if (!f) return;
  found = found.filter((x) => x !== f);
  if (skip) ignored.add(f.sha);
  else await importClip(f, waiting().find((j) => j.id === put.dataset.vfjob) || {});
  renderFound();
};
setInterval(() => ($('#vfAuto').checked || $('#page-flow').classList.contains('active')) && lookForClips(), 5000);
loadFactory().then(loadFlow);

/* your own finished videos (Library page): choosing them starts everything */
$('#btnToUpload').onclick = () => show('library');
$('#btnSubsPick').onclick = () => pickVideos(true, startUpload);
async function startUpload(picked) {
  if (picked.length > 8) toast('Up to 8 videos at a time: the first 8 are used', true);
  const files = picked.slice(0, 8), post = $('#subsPost').checked, burn = $('#subsBurn').checked, about = $('#subsAbout').value.trim(), shorts = $('#subsMode').value === 'join' ? [files] : files.map((f) => [f]);
  const own = { title: $('#subsTitle').value.trim(), description: $('#subsDesc').value.trim(), tags: splitTags($('#subsTags').value) };
  if ((own.title || own.description || own.tags.length) && shorts.length > 1) return toast('Your own title, description and tags fit one short: choose one video, or join them', true);
  // All are set up first, so every one belongs to the channel you pressed this on even if you switch channels meanwhile;
  // then sent to the PC (after that you may close the page), then made one after the other.
  const made = [];
  for (const group of shorts) {
    const id = await call('flow_add', { own, name: group[0].name, clips: group.length, burn, about }).catch(() => null);
    if (!id) continue; // the error was shown
    flowPrefs.set(id, { sound: 'flow', post });
    upNames.set(id, group[0].name);
    made.push([id, group]);
  }
  if (made.length) ['#subsAbout', '#subsTitle', '#subsDesc', '#subsTags'].forEach((k) => ($(k).value = '')); // they were about these videos
  await loadFlow();
  loadJobs();
  const ready = [];
  for (const [id, group] of made) if (await withFlow(id, 'Sending videos to your PC…', () => sendClips(id, 0, group))) ready.push([id, group.length]);
  const open = made.length === 1 && !post;
  for (const [id, n] of ready) withFlow(id, 'Making your short…', () => makeFlow(id, n, 'flow', post)).then(async (ok) => {
    if (!ok || !open) return;
    await loadJobs();
    const j = jobs.find((x) => x.id === id);
    // Ready: look at its title, description and tags before you post it.
    if (j && j.video && $('#page-library').classList.contains('active') && $('#modal').classList.contains('hidden')) openModal(j);
  });
}

/* ---------- full autopilot (every channel) ---------- */
function renderPilot(r) {
  const p = r.settings;
  $('#fpOn').checked = p.enabled;
  if (document.activeElement !== $('#fpPer')) $('#fpPer').value = p.per_day;
  if (document.activeElement !== $('#fpHours')) $('#fpHours').value = p.hours;
  if (document.activeElement !== $('#fpPost')) $('#fpPost').value = p.post_hours || '07:00-22:00';
  $('#autoCard').style.opacity = p.enabled ? 0.55 : '';
  setText($('#fpState'), p.enabled ? 'Running' : 'Paused');
  renderMacPilot(r);
  renderChans(r);
  if ($('#fpBody').contains(document.activeElement)) return; // never redraw under a box you are typing in
  setHTML($('#fpBody'), `<p style="margin:0 0 6px">${!p.enabled ? 'Off.' : r.open ? 'Inside the default making hours.' : `Outside the making hours (${esc(p.hours)}): the PC stays light; YouTube keeps releasing the shorts already scheduled.`}</p>
    <div class="tablewrap"><table class="an-table"><tr><th>Channel</th><th title="Empty = the number above. 0 = leave this channel out">Shorts a day</th><th class="num" title="Scheduled on YouTube in the next 3 days and not live yet, or made and about to go up">Waiting to go live</th><th>Now</th><th>Last scheduled</th></tr>
    ${arr(r.channels).map((c) => `<tr><td><b>${esc(c.title || c.id)}</b>${c.story ? ' <span class="muted small">stories</span>' : ''}</td>
      <td><input class="perday" type="number" min="0" max="20" data-pilot-ch="${esc(c.id)}" value="${c.per_day == null ? '' : num(c.per_day)}" placeholder="${num(p.per_day)}" aria-label="Shorts a day for ${esc(c.title || c.id)}" /></td>
      <td class="num">${num(c.waiting)} / ${num(c.target ?? p.per_day)}</td><td>${esc(c.hold || (c.making ? `making (${c.making} lined up)` : 'finding ideas'))}</td>
      <td class="muted small">${esc(c.last || '')}</td></tr>`).join('')}</table></div>`);
}
$('#fpBody').addEventListener('change', async (e) => {
  const el = e.target.closest('[data-pilot-ch]');
  if (!el) return;
  const v = el.value.trim();
  const r = await call('autopilot_channel', { id: el.dataset.pilotCh, perDay: v === '' ? null : Math.max(0, Math.min(20, Math.round(+v) || 0)) }).catch(() => null);
  el.blur();
  if (r) {
    renderPilot(r);
    toast('Saved for this channel');
  }
});
/** The PC is off: what this Mac's autopilot does in its place (the channels the PC automates, by its copied plan). */
function renderMacPilot(r) {
  const box = $('#apMac');
  box.classList.toggle('hidden', !(REMOTE && fallback));
  if (!(REMOTE && fallback)) return;
  if (!AUTOMATES.has(where.state)) return ($('#apMacText').textContent = `${where.state === 'closed' ? WAITS_CLOSED : WAITS_UNSEEN}. What you make by hand is made on this Mac.`);
  const on = arr(r.channels).filter((c) => c.on), now = on.filter((c) => !c.hold);
  const head = on.length ? `PC is off: this Mac is running automation for ${on.length} channel${on.length > 1 ? 's' : ''} with Mac models` : "PC is off: no channel the PC automates has its plan on this Mac yet, so nothing is automated here";
  const doing = now.length ? `Making now: ${now.map((c) => `${c.title || c.id}${c.making ? ` (${c.making} lined up)` : ''}`).join(', ')}` : on.length ? `Waiting: ${on.map((c) => `${c.title || c.id}: ${c.hold}`).join(' · ')}` : '';
  $('#apMacText').textContent = doing ? `${head}. ${doing}.` : `${head}.`;
  box.title = "Kokoro, Whisper, stock or ChatGPT pictures and the script writer picked in Settings. What it makes goes up at the PC's posting times; anything not posted when the PC comes back stays in this Mac's Library for you.";
}
/* ---------- the autopilot's brain, per channel ---------- */
const ARM = { hit: 'Proven', variant: 'Variant', test: 'New idea' };
const ARM_HINT = { hit: "made on the channel's winning formula", variant: 'the formula with one thing changed, to see if it does better', test: 'a new idea, to find the next winner' };
const KIND = { thinking: 'Thinking', learned: 'Learned', plan: 'Plan', you: 'You', made: 'Made' };
let brainCh = null, brainData = null, pilotChannels = [];
const hhmmOf = (t) => new Date(t * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
function renderChans(r) {
  pilotChannels = arr(r.channels);
  if (!brainCh || !pilotChannels.some((c) => c.id === brainCh)) brainCh = (pilotChannels.find((c) => c.id === settings.active_channel) || pilotChannels[0] || {}).id || null;
  setHTML($('#apChans'), pilotChannels.map((c) => {
    const off = !c.on, busy = !c.hold;
    return `<div class="ap-chan${c.id === brainCh ? ' sel' : ''}${off ? ' is-off' : ''}"><button class="ap-chan-pick" data-brain="${esc(c.id)}" aria-pressed="${c.id === brainCh}">
      <span class="ap-dot ${off ? 'off' : busy ? 'on' : 'wait'}" aria-hidden="true"></span><span class="ap-chan-name">${esc(c.title || c.id)}</span>
      <span class="ap-chan-sub">${off ? 'not automated' : `${num(c.waiting)}/${num(c.target)} ready`}</span></button>
      <label class="switch small-switch" title="Automate ${esc(c.title || c.id)}"><input type="checkbox" data-pilot-on="${esc(c.id)}" ${c.on ? 'checked' : ''} aria-label="Automate ${esc(c.title || c.id)}" /><span></span></label></div>`;
  }).join(''));
}
$('#apChans').addEventListener('click', (e) => {
  const b = e.target.closest('[data-brain]');
  if (!b) return;
  brainCh = b.dataset.brain;
  $$('#apChans .ap-chan').forEach((x) => x.classList.toggle('sel', x.contains(b)));
  $$('#apChans [data-brain]').forEach((x) => x.setAttribute('aria-pressed', x === b));
  loadBrain();
});
/** Automate one channel, or stop: the others are not touched. */
async function setChannelOn(id, on, el) {
  const title = (pilotChannels.find((c) => c.id === id) || {}).title || 'this channel';
  const r = await call('brain_on', { id, on, tzOffsetMin: new Date().getTimezoneOffset() }).catch(() => null);
  if (!r) {
    if (el) el.checked = !on;
    return;
  }
  renderPilot(r);
  toast(on ? `Automating ${title}${r.settings.enabled ? '' : ' (the autopilot is paused)'}` : `Stopped automating ${title}`);
  if (id === brainCh) loadBrain();
}
$('#apChans').addEventListener('change', (e) => {
  const s = e.target.closest('[data-pilot-on]');
  if (s) setChannelOn(s.dataset.pilotOn, s.checked, s);
});
async function loadBrain() {
  if (!brainCh) return;
  const id = brainCh;
  const r = await call('brain_status', { id }, { quiet: true }).catch((e) => ({ error: String(e) }));
  if (id !== brainCh) return;
  if (r.error) return setHTML($('#brainPanel'), `<p class="note err">${esc(r.error)}</p>`);
  brainData = r;
  renderBrain();
}
function renderBrain() {
  const r = brainData, b = r.brain || {}, cap = r.capacity || {}, mix = b.mix || {}, arms = b.arms || {};
  if ($('#brainPanel').contains(document.activeElement) && document.activeElement.matches('input, select')) return; // never redraw under a box you are typing in
  const status = !r.on ? 'Not automated' : !r.running ? 'Paused for every channel' : r.hold ? cap0(r.hold) : 'Working now';
  const slots = arr(r.plan);
  const pct = (a) => Math.round(+mix[a] || 0);
  const score = (a) => (arms[a] && arms[a].score != null ? `${arms[a].score.toFixed(2)}× normal · ${arms[a].n} results` : `${(arms[a] && arms[a].n) || 0} results so far`);
  const exps = arr(b.experiments);
  $('#brainPanel').innerHTML = `
    <div class="ap-top">
      <div><div class="row"><h2>${esc(r.title)}</h2><label class="row ap-on"><label class="switch"><input type="checkbox" id="brainOn" ${r.on ? 'checked' : ''} aria-label="Automate this channel" /><span></span></label><b>${r.on ? 'Automated' : 'Automate this channel'}</b></label></div><p class="ap-status">${esc(status)}${r.story ? ' · story channel: makes the next part' : ''}</p>${r.elsewhere > 0 ? `<p class="ap-elsewhere" title="${num(r.elsewhere)} recent upload${r.elsewhere > 1 ? 's' : ''} on this channel's YouTube were not made on this computer">Also automated elsewhere? Both computers share YouTube's count, but it's safest to automate each channel on one computer.</p>` : ''}</div>
      <div class="ap-cap" title="${esc(arr(cap.parts).map((p) => `${p.what}: ${p.n}`).join(' · '))}">
        <span class="ap-big">${num(cap.can || 0)}</span><span>more it can make today<br><span class="muted small">limited by ${esc(cap.limited_by || '–')}${cap.minutes_each ? ` · about ${cap.minutes_each} min each` : ''}</span></span>
      </div>
    </div>
    <div class="ap-cols">
      <section aria-labelledby="apToday"><h3 id="apToday">Today</h3>
        ${slots.length ? `<ol class="ap-plan">${slots.map((s) => `<li class="ap-slot st-${esc(s.status.split(' ').join('-'))}">
          <time>${s.at ? hhmmOf(s.at) : '—'}</time><span class="ap-arm ${esc(s.arm || 'none')}" title="${esc(ARM_HINT[s.arm] || '')}">${esc(ARM[s.arm] || 'Manual')}</span>
          <span class="ap-slot-title">${s.title ? esc(s.title) : '<span class="muted">to be planned</span>'}</span><span class="ap-slot-status">${esc(s.status)}${s.mac ? ' · made on the Mac' : ''}</span></li>`).join('')}</ol>`
          : `<p class="muted small">Nothing planned for today${r.per_day === 0 ? ': this channel is off' : ''}.</p>`}
        <h3>Mix</h3>
        <div class="ap-mix">${['hit', 'variant', 'test'].map((a) => `<div class="ap-mix-row"><span class="ap-arm ${a}">${ARM[a]}</span><span class="ap-bar"><i style="width:${pct(a)}%"></i></span><b>${pct(a)}%</b><span class="muted small">${esc(score(a))}</span></div>`).join('')}</div>
        <p class="muted small">${b.locked ? 'You fixed this mix.' : 'It moves the mix 5 points at a time towards what does better, once each kind has 3 results.'}</p>
        <h3>What it is testing</h3>
        <ul class="ap-learn">
          <li><b>Next change:</b> ${b.next_test && b.next_test.variable ? `${esc(b.next_test.variable)}<span class="muted small"> · ${esc(b.next_test.hypothesis || '')}</span>` : '<span class="muted">none yet; it picks one when it reviews results</span>'}</li>
          <li><b>Kept:</b> ${arr(b.adopted).length ? arr(b.adopted).map(esc).join(', ') : '<span class="muted">nothing yet</span>'}</li>
          <li><b>Dropped:</b> ${arr(b.dropped).length ? arr(b.dropped).map(esc).join(', ') : '<span class="muted">nothing yet</span>'}</li>
          ${r.has_formula ? '' : '<li class="warn">No winning formula yet: every short is a new idea. Analytics → Winning formula builds one once 3 shorts are public.</li>'}
        </ul>
      </section>
      <section aria-labelledby="apThink" class="ap-think"><div class="row between"><h3 id="apThink">What it is thinking</h3><button class="small" id="brainThink">Review results now</button></div>
        <ol class="ap-journal">${arr(b.journal).length ? arr(b.journal).map((n) => `<li class="${esc(n.kind)}"><span class="ap-kind">${esc(KIND[n.kind] || n.kind)}</span><p>${esc(n.text)}</p><time>${ago(n.t)}</time></li>`).join('')
          : '<li class="muted small">Nothing yet. It writes here when it plans a day, reviews results or changes course.</li>'}</ol>
      </section>
    </div>
    <section aria-labelledby="apExp"><h3 id="apExp">Recent shorts and how they did <span class="hint">views 24 hours after going live, against this channel's normal</span></h3>
      ${exps.length ? `<div class="tablewrap"><table class="ap-table"><thead><tr><th>Made</th><th>Kind</th><th>Short</th><th>Change tested</th><th class="num">24h views</th><th class="num">vs normal</th></tr></thead><tbody>
        ${exps.map((e) => `<tr><td>${ago(e.at)}</td><td><span class="ap-arm ${esc(e.arm)}">${esc(ARM[e.arm] || e.arm)}</span></td><td>${esc(e.title || e.idea)}<span class="muted small"> · ${esc(e.status)}</span></td>
          <td>${esc(e.variable || '–')}</td><td class="num">${e.views_24h != null ? num(e.views_24h) : '–'}</td><td class="num ${e.score >= 1.2 ? 'good' : e.score != null && e.score < 0.8 ? 'bad' : ''}">${e.score != null ? `${e.score.toFixed(2)}×` : 'waiting'}</td></tr>`).join('')}</tbody></table></div>`
        : '<p class="muted small">No autopilot shorts yet for this channel.</p>'}
    </section>
    <details class="ap-more"><summary>This channel's settings</summary>
      <div class="grid3">
        <div><label class="lbl" for="bPer">Shorts a day <span class="hint">empty = ${num(r.default_per_day)}</span></label><input id="bPer" type="number" min="1" max="20" value="${r.per_day == null ? '' : r.per_day}" placeholder="${num(r.default_per_day)}" /></div>
        <div><label class="lbl" for="bHours">Making hours <span class="hint">empty = ${esc(r.default_hours)}</span></label><input id="bHours" value="${esc(r.hours || '')}" placeholder="${esc(r.default_hours)}" /></div>
        <div><label class="lbl" for="bPost">Posting hours <span class="hint">empty = ${esc(r.default_post_hours)}</span></label><input id="bPost" value="${esc(r.post_hours || '')}" placeholder="${esc(r.default_post_hours)}" /></div>
      </div>
      <div class="grid3">${['hit', 'variant', 'test'].map((a) => `<div><label class="lbl" for="bMix-${a}">${ARM[a]} % <span class="hint">${esc(ARM_HINT[a])}</span></label><input id="bMix-${a}" type="number" min="0" max="100" value="${pct(a)}" /></div>`).join('')}</div>
      <label class="row" style="margin-top:10px"><input type="checkbox" id="bLocked" ${b.locked ? 'checked' : ''} /> <span>Keep my mix (don't learn it from results)</span></label>
      ${r.auto_publish ? '' : '<p class="note warn">Auto-publish is off for this channel: the autopilot makes shorts and leaves them in the Library for you. Turn it on in Director.</p>'}
      <div class="row end"><button class="primary" id="brainSave">Save for this channel</button></div>
    </details>`;
}
const cap0 = (s) => String(s || '').replace(/^./, (c) => c.toUpperCase());
$('#brainPanel').addEventListener('change', (e) => {
  if (e.target.id === 'brainOn') setChannelOn(brainCh, e.target.checked, e.target);
});
$('#brainPanel').addEventListener('click', async (e) => {
  if (e.target.id === 'brainThink') return task('Reviewing results and planning what to try next…', async () => {
    await call('brain_think', { id: brainCh });
    await loadBrain();
  });
  if (e.target.id !== 'brainSave') return;
  const v = (k) => $(k).value.trim(), mix = { hit: +v('#bMix-hit') || 0, variant: +v('#bMix-variant') || 0, test: +v('#bMix-test') || 0 };
  if (Math.round(mix.hit + mix.variant + mix.test) !== 100) return toast('The mix must add up to 100%', true);
  await call('brain_set', { id: brainCh, perDay: v('#bPer') === '' ? null : Math.max(1, Math.min(20, Math.round(+v('#bPer')) || 1)), hours: v('#bHours'), postHours: v('#bPost'), mix, locked: $('#bLocked').checked })
    .then(() => toast('Saved for this channel')).catch(() => {});
  document.activeElement.blur();
  loadPilot();
});
async function loadPilot() {
  const r = await call('autopilot_status', {}, { quiet: true }).catch(() => null);
  if (!r) return;
  renderPilot(r);
  loadBrain();
  // Clocks changed (daylight saving, or this PC moved zone): keep the work hours on local time.
  if (r.settings.enabled && !REMOTE && r.settings.tz_offset_min !== new Date().getTimezoneOffset()) savePilot();
}
async function savePilot() {
  if ($('#fpOn').checked && !info.connected) {
    $('#fpOn').checked = false;
    return toast('Connect YouTube in Settings first', true);
  }
  const r = await call('autopilot_set', {
    enabled: $('#fpOn').checked, perDay: Math.max(1, Math.min(20, +$('#fpPer').value || 10)),
    hours: $('#fpHours').value.trim() || '02:00-07:00, 20:00-00:00', postHours: $('#fpPost').value.trim() || '07:00-22:00',
    tzOffsetMin: new Date().getTimezoneOffset(),
  }).catch(() => null);
  if (r) {
    renderPilot(r);
    toast(r.settings.enabled ? 'Full autopilot is on' : 'Full autopilot saved');
  } else loadPilot();
}
['#fpOn', '#fpPer', '#fpHours', '#fpPost'].forEach((s) => ($(s).onchange = savePilot));
const pilotShown = () => $('#page-autopilot').classList.contains('active');
listen('autopilot-changed', () => pilotShown() && loadPilot());
setInterval(() => pilotShown() && loadPilot(), 60 * 1000);
$$('nav button[data-page="autopilot"]').forEach((b) => b.addEventListener('click', () => setTimeout(loadPilot, 0)));

$('#confettiPref').value = localStorage.getItem('aiyt-confetti') || 'on';
$('#confettiPref').onchange = (e) => localStorage.setItem('aiyt-confetti', e.target.value);

/* ---------- library: select all / half / none ---------- */
function readyToPost() {
  return jobs.filter((j) => !PUBLISHED.includes(j.status) && uploadable(j)).sort((a, b) => a.created - b.created);
}
$('#selAll').onclick = () => {
  readyToPost().forEach((j) => selected.add(j.id));
  renderJobs();
};
$('#selHalf').onclick = () => {
  // The older half: post those now, keep the newer half for later.
  const ready = readyToPost();
  selected.clear();
  ready.slice(0, Math.ceil(ready.length / 2)).forEach((j) => selected.add(j.id));
  renderJobs();
};
$('#selNone').onclick = () => {
  selected.clear();
  renderJobs();
};

/* ---------- published: YouTube's processing status ---------- */
let ytState = {};
async function loadYtState() {
  if (!info.connected) return;
  ytState = (await call('published_status', {}, { quiet: true }).catch(() => null)) || {};
  renderJobs();
}
const YT_STATE = {
  processing: ['mid', 'YouTube is still processing this video'],
  failed: ['bad', 'YouTube processing failed'],
  rejected: ['bad', 'YouTube rejected this video'],
  deleted: ['bad', 'Deleted on YouTube'],
  missing: ['bad', 'Not found on YouTube'],
};
let channelNames = {};
// Every card says which channel it belongs to; once on YouTube the badge turns green when YouTube confirms the account.
function ytLine(j) {
  const y = (j.video_id && ytState[j.video_id]) || {};
  const mine = channelNames[j.channel_id] || '';
  const where = y.channel_ok === true ? `<span class="badge good" title="Checked on YouTube: this video is on ${esc(y.channel)}">✓ ${esc(y.channel)}</span>`
    : y.channel_ok === false ? `<span class="badge bad" title="This video is on another YouTube account">On ${esc(y.channel || 'another channel')}</span>`
    : mine ? `<span class="badge chan" title="${j.video_id ? 'Uploaded to' : 'Made for'} ${esc(mine)}: it can only be uploaded to this channel's account">${esc(mine)}</span>` : '';
  if (!YT_STATE[y.state]) return where ? `<div class="sub">${where}</div>` : '';
  const [cls, text] = YT_STATE[y.state];
  const why = { duplicate: 'a duplicate of another upload', copyright: 'copyright claim', uploaderAccountSuspended: 'account suspended' }[y.reason] || y.reason || '';
  return `<div class="sub">${where} <span class="badge ${cls}">${esc(y.state)}</span> ${esc(text)}${why ? `: ${esc(why)}` : ''}</div>`;
}

/* ---------- call-to-action rate: show auto-tuned values too ---------- */
function ensureCtaOption() {
  const sel = $('[data-setting="cta_rate"]');
  const v = String(settings.cta_rate ?? 33);
  if (![...sel.options].some((o) => o.value === v)) {
    const o = document.createElement('option');
    o.value = v;
    o.textContent = `${v}% of shorts (auto-tuned)`;
    sel.append(o);
  }
  sel.value = v;
}

/* ---------- channels: switcher + new-channel setup ---------- */
function artNote(r) {
  if (!r) return '';
  if (r === 'ai') return 'Banner and profile picture designed by AI, with your channel name as the logo.';
  return 'Simple styled art for now: AI-designed art needs an image model (a Gemini key with billing, or a local image model). Press “Regenerate AI art” once one is set up.';
}
async function loadChannels() {
  const r = await call('list_channels', {}, { quiet: true }).catch(() => ({ channels: [], active: '' }));
  const list = arr(r.channels);
  channelNames = Object.fromEntries(list.map((c) => [c.id, c.title || c.id]));
  if (jobs.length) renderJobs();
  renderChanSel(list, r.active);
}
function renderChanSel(list, active) {
  const sel = $('#chanSel');
  setHTML(sel, (list.length ? '' : '<option value="">No channel linked</option>') +
    list.map((c) => `<option value="${esc(c.id)}">${esc(c.title || c.id)}</option>`).join('') +
    list.map((c) => `<option value="quick:${esc(c.id)}">Make 3 now: ${esc(c.title || c.id)}</option>`).join('') + '<option value="__add">＋ Add a channel…</option>');
  sel.value = active || '';
  setText($('#vodFor'), vodForText());
}
$('#chanSel').onchange = async (e) => {
  const v = e.target.value;
  if (v.startsWith('quick:')) {
    const id = v.slice(6);
    if (id === settings.active_channel) {
      loadChannels();
      return openQuick();
    }
    sessionStorage.setItem('aiyt-quick', '1'); // reopen the quick window after switching channel
    try {
      await call('switch_channel', { id });
      location.reload();
    } catch {
      loadChannels();
    }
    return;
  }
  if (v === '__add') {
    if (!settings.google_client_id || !settings.google_client_secret) {
      toast('Add your Google OAuth client ID and secret in Settings first', true);
      loadChannels();
      return show('settings');
    }
    toast('Sign in in your browser and pick the channel to add…');
    try {
      const name = await call('yt_connect');
      toast(`Linked ${name}`);
      location.reload(); // everything reloads for the new channel
    } catch {
      loadChannels();
    }
    return;
  }
  if (!v) return;
  try {
    await call('switch_channel', { id: v });
    location.reload();
  } catch {
    loadChannels();
  }
};
function showSetupPrompt() {
  // A freshly linked channel has no profile yet: offer the full setup.
  const fresh = info.connected && !settings.channel_about;
  $('#setupBox').innerHTML = fresh
    ? `<div class="card smart"><div class="row between"><div><h3 style="margin:0 0 4px">New channel: let's set it up</h3>
        <div class="muted small">The AI designs the banner and profile picture, and writes the description, keywords, handle ideas and content pillars, then applies them to YouTube for you.</div></div>
        <button class="primary" id="btnSetupNow">Set up this channel</button></div></div>`
    : '';
  if (fresh) $('#btnSetupNow').onclick = () => {
    show('rebrand');
    $('#rbNiche').focus();
  };
}

/* ---------- stories ---------- */
let story = { prefs: {}, series: [], tools: {} };
async function loadStories() {
  story = await call('story_status', {}, { quiet: true }).catch(() => story);
  const p = story.prefs || {};
  $('#stEnabled').value = String(!!p.enabled);
  const fastOpt = $('#stStyle option[value="fast"]'), fastOk = !!(story.tools || {}).fast;
  fastOpt.disabled = !fastOk;
  fastOpt.textContent = fastOk ? 'Fast: drawn with code' : 'Fast: drawn with code (next update)';
  $('#stStyle').value = p.style === 'fast' && !fastOk ? 'pixel' : p.style || 'pixel';
  $('#stSecs').value = p.seconds || 40;
  $('#stSecsOut').textContent = `${$('#stSecs').value}s`;
  $('#stParts').value = p.parts || 10;
  $('#stImages').value = p.images || 'local';
  if ($('#stNarrator').options.length) $('#stNarrator').value = p.narrator_voice || 'bm_george';
  // This channel's story niche (empty until worked out: then Find popular stories reads the channel itself).
  if (document.activeElement !== $('#stNiche')) $('#stNiche').value = (story.research && story.research.niche) || story.niche || '';
  $('#stAutorun').checked = !!(p.enabled && p.autorun);
  renderAutoState();
  renderStoryTools();
  if (story.research) renderStoryResearch(story.research);
  renderSeries();
}
function renderAutoState() {
  const a = story.auto || {}, on = $('#stAutorun').checked;
  $('#stAutoCard').classList.toggle('on', on);
  const resume = a.blocked_until > a.now ? fmt(new Date(a.blocked_until * 1000)) : '';
  $('#stAutoState').textContent = !on
    ? "Off. Turn it on and the app makes the next part of your story and publishes it, part after part, until YouTube's daily upload limit for this channel, then carries on when the limit resets. When a story ends it starts a new one from what is popular now. Runs while this app is open."
    : !a.connected ? 'On, but this channel is not linked to YouTube: link it in Settings.'
    : resume ? `On · daily upload limit reached. Carries on at ${resume}.`
    : a.running ? 'On · making and publishing parts now (see the queue, bottom right).'
    : 'On · starting within a minute.';
}
$('#stAutorun').onchange = async () => {
  if ($('#stAutorun').checked && !info.connected) {
    $('#stAutorun').checked = false;
    return toast('Link this channel to YouTube in Settings first', true);
  }
  if ($('#stAutorun').checked) $('#stEnabled').value = 'true'; // auto-publishing stories makes this a story channel
  await saveStoryPrefs();
  toast($('#stAutorun').checked ? 'Auto make & publish is on for this channel' : 'Auto make & publish is off. A part being made now still finishes (press Cancel to stop it).');
  loadStories();
};
listen('story-changed', () => $('#page-stories').classList.contains('active') && loadStories());
function storyPrefs() {
  return { enabled: $('#stEnabled').value === 'true', style: $('#stStyle').value, seconds: +$('#stSecs').value, images: $('#stImages').value,
    narrator_voice: $('#stNarrator').value || 'bm_george', parts: Math.max(1, Math.min(50, +$('#stParts').value || 10)),
    autorun: $('#stEnabled').value === 'true' && $('#stAutorun').checked };
}
async function saveStoryPrefs() {
  $('#stSecsOut').textContent = `${$('#stSecs').value}s`;
  await call('story_prefs', { prefs: storyPrefs() });
  story.prefs = storyPrefs();
  $('#stAutorun').checked = story.prefs.autorun;
  renderAutoState();
  renderStoryTools();
}
['#stEnabled', '#stStyle', '#stSecs', '#stParts', '#stImages', '#stNarrator'].forEach((s) => ($(s).onchange = saveStoryPrefs));
$('#stSecs').oninput = () => ($('#stSecsOut').textContent = `${$('#stSecs').value}s`);

function renderStoryTools() {
  const t = story.tools || {}, slowLocal = ['slow', 'pixel'].includes($('#stStyle').value) && $('#stImages').value === 'local';
  $('#stStyleNote').textContent = $('#stStyle').value === 'pixel'
    ? 'Best: retro 8-bit pixel-art pictures, an RPG dialogue box for the subtitles, every voice line checked by ear. About 4-6 minutes a part.'
    : $('#stStyle').value === 'fast'
    ? 'Fast: characters and places are drawn with code. About 1-2 minutes a part, no picture AI needed.'
    : `Slow: one AI picture per scene (${$('#stImages').value === 'local' ? 'about 9 seconds each on your GPU' : 'Gemini, paid key'}). About 3-4 minutes a part.`;
  let html = '';
  if (!t.node) html = `Story videos are animated with GiveMotion, which needs <b>Node.js</b>. Install it (<code>${isMac() ? 'brew install node' : 'winget install OpenJS.NodeJS.LTS'}</code>), then restart AIYT Studio.`;
  else if (!t.animator || (slowLocal && !t.pictures)) {
    const parts = [!t.animator && 'the story animator (~150 MB)', slowLocal && !t.pictures && 'local pictures for the Slow style (~8.5 GB)'].filter(Boolean);
    html = `One-time setup: ${parts.join(' and ')}. <button class="primary" id="btnStSetup">Set up now</button>`;
  }
  $('#stSetup').innerHTML = html ? `<div class="card smart"><div class="small">${html}</div></div>` : '';
  if ($('#btnStSetup')) $('#btnStSetup').onclick = () => {
    toast('Setting up the story tools in the background. You can keep working; progress is in the queue window (bottom right).');
    task('Setting up the story tools…', async () => {
      await call('setup_story_tools', { pictures: slowLocal && !t.pictures });
      toast('Story tools ready');
      loadStories();
    });
  };
}

function renderStoryResearch(r) {
  const ideas = arr(r.ideas);
  $('#stResearch').innerHTML = `${arr(r.insights).length ? `<b>What works now${r.niche ? ` in ${esc(r.niche)}` : ''}</b><ul>${arr(r.insights).map((x) => `<li>${esc(x)}</li>`).join('')}</ul>` : ''}
    <div class="niche-grid">${ideas.map((i, k) => `<div class="niche"><b>${esc(i.title)}</b><p>${esc(i.premise)}</p>
      <p class="muted small">“${esc(i.hook)}”</p><p class="muted small">${esc(i.why)} · ${num(i.parts)} parts</p>
      <button data-idea="${k}">Start this series</button></div>`).join('')}</div>
    ${arr(r.top_videos).length ? `<details><summary>The most-viewed stories it studied</summary><ul>${arr(r.top_videos).map((v) => `<li>${esc(v.title)} · ${num(v.views)} views</li>`).join('')}</ul></details>` : ''}`;
  $$('#stResearch [data-idea]').forEach((b) => (b.onclick = () => {
    const i = ideas[b.dataset.idea];
    newSeries(`${i.title}: ${i.premise} First line: ${i.hook}`);
  }));
}
$('#btnStResearch').onclick = () => task('Finding the most popular stories in your niche…', async () => {
  renderStoryResearch(await call('story_research', { niche: $('#stNiche').value.trim() }));
  log('Story research ready');
});

function newSeries(idea) {
  return task('Creating the series and its characters…', async () => {
    const se = await call('story_new', { idea, style: $('#stStyle').value });
    toast(`Series “${se.title}” created. Press Make next part.`);
    $('#stIdea').value = '';
    await loadStories();
  });
}
$('#btnStNew').onclick = () => {
  const idea = $('#stIdea').value.trim();
  if (!idea) return toast('Describe the story idea first, or pick one from Find popular stories', true);
  newSeries(idea);
};

function partState(p) {
  const j = jobs.find((x) => x.id === p.job_id);
  if (!j) return '<span class="badge">deleted</span>';
  return `<span class="badge ${esc(j.status)}">${esc(j.status === 'uploaded' ? 'live' : j.status === 'draft' ? 'ready' : j.status)}</span>`;
}
function renderSeries() {
  const list = arr(story.series);
  $('#stSeries').innerHTML = list.length ? list.map((se) => {
    const done = arr(se.parts).length >= (se.planned || 1);
    return `<div class="card series" data-id="${esc(se.id)}">
      <div class="row between"><div><h3 style="margin:0">${esc(se.title)}</h3>
        <div class="muted small">${esc(se.style === 'pixel' ? '8-bit pixel art' : se.style === 'slow' ? 'Slow · AI pictures' : 'Fast · drawn with code')} · ${arr(se.parts).length} of ${num(se.planned)} parts</div></div>
        <div class="row">${done ? '<span class="badge good">Story finished</span>' : `<button class="primary" data-sa="next">Make next part</button><button data-sa="rest">Make all ${se.planned - arr(se.parts).length} left</button>`}<button data-sa="more" title="Plan 5 more parts for this story">+5 parts</button>
        <button class="ghost danger" data-sa="del">Delete</button></div></div>
      <p>${esc(se.premise)}</p>
      <div class="row wrap">${arr(se.characters).map((c) => `<span class="badge" style="border-left:6px solid ${esc(c.caption)}">${esc(c.name)} · ${esc(se.style === 'slow' ? 'AI picture' : c.kind.replace(/_/g, ' '))} · ${esc(c.voice)}</span>`).join('')}</div>
      ${arr(se.parts).length ? `<ol class="parts">${arr(se.parts).map((p) => `<li>${partState(p)} <b>${esc(p.title)}</b><div class="muted small">${esc(p.summary)}</div></li>`).join('')}</ol>` : ''}
    </div>`;
  }).join('') : '<div class="empty">No series yet. Find popular stories or type your own idea above.</div>';
}
$('#stSeries').onclick = async (e) => {
  const b = e.target.closest('[data-sa]'), card = e.target.closest('.series');
  if (!b || !card) return;
  const se = arr(story.series).find((x) => x.id === card.dataset.id);
  if (b.dataset.sa === 'del') {
    if (!b.dataset.armed) {
      b.dataset.armed = '1';
      b.textContent = 'Sure? Parts stay in the Library';
      return setTimeout(() => { delete b.dataset.armed; b.textContent = 'Delete'; }, 3000);
    }
    await call('story_delete', { id: se.id });
    return loadStories();
  }
  if (b.dataset.sa === 'more') {
    await call('story_extend', { id: se.id, more: 5 });
    toast(`"${se.title}" now runs to ${se.planned + 5} parts`);
    return loadStories();
  }
  const count = b.dataset.sa === 'next' ? 1 : se.planned - arr(se.parts).length;
  task(`Making ${count} part(s) of “${se.title}”…`, async () => {
    const made = await call('story_make', { series: se.id, count, autoUpload: $('#stAuto').checked });
    toast(`${made} part(s) made. Review them in the Library.`);
    await loadJobs();
    loadStories();
  });
};

/* ---------- new channel wizard ---------- */
let wzPicked = null;
async function initWizard() {
  $('#wzWriter').innerHTML = '<option value="">My current AI (sidebar)</option>' + WRITERS.map((w) => `<option value="${w.v}">${w.name}</option>`).join('');
  // Channel art is made in the cloud by ChatGPT when its app is there, so this computer does not have to paint it.
  $('#wzImage').value = settings.image_model === 'gemini' ? 'gemini' : info.tools.codex ? 'chatgpt' : settings.image_model || 'flux';
  await renderImageState();
  const kit = await call('pending_kit', {}, { quiet: true }).catch(() => null);
  if (kit) {
    // A designed channel is waiting to be created and linked.
    brand = kit;
    brand.pending = true;
    $('#rbNiche').value = kit.niche || '';
    renderBrand();
  }
}
async function renderImageState() {
  const st = await call('flux_status', {}, { quiet: true }).catch(() => ({}));
  const txt = st.ready ? '✓ FLUX installed' : 'FLUX not installed yet';
  $('#wzImgState').textContent = $('#wzImage').value === 'chatgpt' ? (info.tools.codex ? '✓ ChatGPT app found' : 'ChatGPT (Codex) app not found') : txt;
  $('#imgState').textContent = txt;
  $('#btnFluxSetup').classList.toggle('hidden', !!st.ready || $('#wzImage').value !== 'flux');
  $('#btnFluxSetup2').disabled = !!st.ready;
  if (st.ready) $('#btnFluxSetup2').textContent = 'FLUX installed ✓';
}
$('#wzImage').onchange = renderImageState;
const setupFlux = () => {
  toast('Downloading FLUX (~10 GB) in the background. You can keep working; progress is in the queue window (bottom right).');
  task('Setting up local FLUX…', async () => {
    await call('setup_flux');
    toast('FLUX is ready: AI images are now free and made on your GPU.');
    renderImageState();
  });
};
$('#btnFluxSetup').onclick = setupFlux;
$('#btnFluxSetup2').onclick = setupFlux;

$('#btnNiches').onclick = () => task('Finding the best niches…', async () => {
  const r = await call('niche_finder', { writer: $('#wzWriter').value, story: $('#wzKind').value === 'story' });
  const list = arr(r.niches);
  const lvl = { low: 'good', medium: 'mid', high: 'bad' }, rpmLvl = { high: 'good', medium: 'mid', low: 'bad' };
  $('#wzNiches').innerHTML = list.map((n, i) => {
    const e = n.evidence || {};
    return `<div class="niche ${i === 0 ? 'picked' : ''}" data-i="${i}"><div class="row between"><b>${esc(n.name)}</b>${i === 0 ? '<span class="badge good">Top pick</span>' : ''}</div>
      <div class="score"><b>${num(n.score)}</b><div class="meter big"><i style="width:${Math.min(100, n.score || 0)}%"></i></div><span class="muted small">success score</span></div>
      <p><b>${esc(n.verdict)}</b> ${esc(n.why)}</p>
      <div class="row wrap"><span class="badge ${lvl[n.competition] || ''}">competition ${esc(n.competition)}</span><span class="badge ${rpmLvl[n.rpm] || ''}">RPM ${esc(n.rpm)}</span><span class="badge ${n.trend === 'rising' ? 'good' : n.trend === 'fading' ? 'bad' : 'mid'}">${esc(n.trend)}</span></div>
      ${e.niche ? `<div class="muted small">This month: ${num(e.median_top10_views)} median views on top Shorts · best ${num(e.best_views)} · ${num(e.over_100k)} over 100K</div>` : ''}
      <ul>${arr(n.first_videos).map((x) => `<li>${esc(x)}</li>`).join('')}</ul>
      <button data-pick="${i}">Choose this niche</button></div>`;
  }).join('') + (r.live_data ? '' : '<p class="note">Scored without live YouTube data (link a channel for real numbers).</p>');
  if (list[0]) $('#rbNiche').value = list[0].name;
  $$('#wzNiches [data-pick]').forEach((b) => (b.onclick = () => {
    $('#rbNiche').value = list[b.dataset.pick].name;
    $$('#wzNiches .niche').forEach((c) => c.classList.toggle('picked', c.dataset.i === b.dataset.pick));
    toast(`Niche: ${list[b.dataset.pick].name}. Now press Design my new channel.`);
  }));
  log('Niche scores ready');
});

$('#btnDesignNew').onclick = () => {
  const niche = $('#rbNiche').value.trim();
  if (!niche) return toast('Pick or type a niche first', true);
  task(`Designing your new “${niche}” channel…`, async () => {
    brand = await call('rebrand', { niche, writer: $('#wzWriter').value, imageModel: $('#wzImage').value, pending: true, story: $('#wzKind').value === 'story' });
    brand.pending = true;
    renderBrand();
  });
};
$('#btnLinkNew').onclick = async () => {
  if (!settings.google_client_id || !settings.google_client_secret) {
    toast('Add your Google OAuth client ID and secret in Settings first (one time)', true);
    return show('settings');
  }
  toast('Sign in in your browser and pick your NEW channel…');
  try {
    const name = await call('yt_connect');
    await task(`Setting up ${name}…`, async () => {
      const msg = await call('launch_channel');
      toast(msg);
    });
    location.reload();
  } catch {}
};

/* ---------- ⚡ make 3 now (per channel) ---------- */
let quickIds = [];
function openQuick() {
  const ch = [...$('#chanSel').options].find((o) => o.value === settings.active_channel);
  $('#qTitle').textContent = `Make 3 shorts now${ch && ch.value ? ` for ${ch.textContent}` : ''}`;
  $('#qStart').classList.remove('hidden');
  $('#qReview').classList.add('hidden');
  $('#quickModal').classList.remove('hidden');
}
$('#qClose').onclick = () => $('#quickModal').classList.add('hidden');
$('#qLater').onclick = () => {
  $('#quickModal').classList.add('hidden');
  toast('Kept as drafts in the Library.');
};
$('#qGo').onclick = () => {
  const auto = $('#qAuto').checked;
  $('#quickModal').classList.add('hidden');
  task(`Making 3 shorts${auto ? ' and uploading them' : ''}…`, async () => {
    quickIds = arr(await call('quick_batch', { count: 3, autoUpload: auto }));
    await loadJobs();
    if (auto) return toast(`Done: ${quickIds.length} shorts made and uploaded.`);
    renderQuickReview();
  });
};
function renderQuickReview() {
  const items = quickIds.map((id) => jobs.find((j) => j.id === id)).filter(Boolean);
  $('#qNote').textContent = items.length ? 'Review them, then publish the ones you like.' : 'Nothing was made (see the activity log).';
  $('#qItems').innerHTML = items.map((j) => `<div class="qi" data-id="${esc(j.id)}">${j.video ? `<video src="${esc(convertFileSrc(j.video))}" controls playsinline></video>` : `<div class="muted small">${esc(j.error || j.status)}</div>`}
    <b>${esc(j.title)}</b><div class="row">${j.video_id ? '<span class="badge uploaded">uploaded</span>' : `${j.video ? '<button class="primary" data-q="pub">Publish</button>' : ''}<button class="danger" data-q="del">Discard</button>`}</div></div>`).join('');
  $('#qStart').classList.add('hidden');
  $('#qReview').classList.remove('hidden');
  $('#quickModal').classList.remove('hidden');
}
$('#qItems').onclick = async (e) => {
  const b = e.target.closest('[data-q]'), card = e.target.closest('.qi');
  if (!b || !card) return;
  const id = card.dataset.id;
  if (b.dataset.q === 'pub') await call('upload', { items: [{ id, privacy: 'public', publish_at: null }] }).catch(() => {});
  else await call('delete_job', { id }).catch(() => {});
  if (b.dataset.q === 'del') quickIds = quickIds.filter((x) => x !== id);
  await loadJobs();
  renderQuickReview();
};
$('#qPublishAll').onclick = async () => {
  const items = quickIds.map((id) => jobs.find((j) => j.id === id)).filter((j) => j && j.video && !j.video_id);
  if (!items.length) return toast('Nothing left to publish');
  await call('upload', { items: items.map((j) => ({ id: j.id, privacy: 'public', publish_at: null })) }).catch(() => {});
  await loadJobs();
  renderQuickReview();
  toast('Published');
};

/* ---------- update notice (GitHub releases) ---------- */
async function checkUpdate() {
  const u = await call('check_update', {}, { quiet: true }).catch(() => null);
  if (!u || !u.newer) return;
  const bar = document.createElement('div');
  bar.className = 'toast';
  bar.innerHTML = `AIYT Studio ${esc(u.latest)} is out (you have ${esc(u.current)}). <a data-link="${esc(u.url)}">Download it</a>`;
  $('#toasts').append(bar);
  setTimeout(() => bar.remove(), 20000);
}

/* ---------- upload limit status (Library) ---------- */
async function renderCap() {
  const u = await call('upload_status', {}, { quiet: true }).catch(() => null);
  if (!u) return;
  const capTxt = u.cap ? ` of ~${u.cap}` : '';
  setText($('#capInfo'), u.blocked_until > u.now
    ? `⏸ Daily upload limit reached${u.cap ? ` (~${u.cap}/day)` : ''}: ${u.queued} queued, uploads resume ${fmt(new Date(u.blocked_until * 1000))} · `
    : `Uploads today: ${u.today}${capTxt}${u.queued ? ` · ${u.queued} queued` : ''} · `);
}

/* ---------- start ---------- */
(async () => {
  renderWhere();
  checkWhere();
  settings = await call('get_settings');
  loadVoices();
  bindSettings();
  $('#apStart').value = $('#libStart').value = defaultStart();
  renderSlots();
  renderComments();
  setClipSrc('youtube');
  loadKokoroVoices();
  loadPiperVoices();
  loadAuto();
  loadPilot();
  ensureCtaOption();
  loadSmartPicks();
  renderGpu();
  renderTaskModels();
  showAbout();
  await refreshChannel();
  loadChannels();
  showSetupPrompt();
  initWizard();
  window.appReady = true; // faceless.js starts its wizard once this is set, whichever script finished first
  if (window.initFaceless) initFaceless();
  checkUpdate();
  if (sessionStorage.getItem('aiyt-quick')) {
    sessionStorage.removeItem('aiyt-quick');
    openQuick();
  }
  renderSwap(); // percentages fill in once usage loads
  loadLive();
  loadJobs();
  loadUsage(false);
  setInterval(() => loadUsage(false), 180000);
})();
