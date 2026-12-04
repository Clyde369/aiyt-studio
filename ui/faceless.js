/* Channel setup → Convert selected channel to Faceless VOD Creator.
   The project is locked to one YouTube channel id: every call names it, and nothing here reads the channel picked in
   the app once a project is open (switching channels reloads the page; the open project comes back by its own id). */
const FX = { started: false, id: '', p: null, step: 0, list: [], ranked: null, cancelArm: false, busy: '' };
const FX_STEPS = ['Channel', 'Sources', 'Rank', 'Direction', 'Brand & drafts', 'Review', 'Pilot', 'Publishing'];
const FX_RIGHTS = [['own', 'My own recording or an official export of my upload'], ['authorized', 'A file from a creator who authorized me'], ['ccby', 'CC BY YouTube link (credited)'], ['none', 'Only identifies the source (no rights)']];
const FX_LENGTHS = [['15-30', '15–30 s'], ['30-45', '30–45 s'], ['45-60', '45–60 s'], ['60-90', '60–90 s']];
const fxIcon = {
  lock: '<svg class="fx-ico" viewBox="0 0 24 24" aria-hidden="true"><rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/></svg>',
  check: '<svg class="fx-ico" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12.5 10 17l9-10"/></svg>',
  folder: '<svg class="fx-ico" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>',
};
const fxStatusName = { draft: 'Draft', applied: 'Applied', canceled: 'Canceled' };
const fxStateName = { approve: 'Needs your approval', cooldown: 'Waiting for YouTube cooldown', scheduled: 'Scheduled', live: 'Live', failed: 'Failed', making: 'Making' };
const fxStateShort = { approve: 'To approve', cooldown: 'Cooldown', scheduled: 'Scheduled', live: 'Live', failed: 'Failed', making: 'Making' };
const fxRightsShort = { own: 'Own', authorized: 'Authorized', ccby: 'CC BY', none: 'None' };

/** Every call carries the locked channel id. */
async function fxCall(cmd, args = {}, label) {
  const id = FX.id;
  if (!id) throw 'No faceless project is open';
  if (label) {
    FX.busy = label;
    renderFx();
  }
  try {
    const v = await call(cmd, { channelId: id, ...args });
    if (v && v.channelId && v.channelId !== id) throw `The answer was for channel ${v.channelId}, not ${id}: nothing shown`;
    if (v && v.channelId === id && 'status' in v) FX.p = v;
    if (v && v.warning) toast(v.warning, true);
    return v;
  } finally {
    if (label) FX.busy = '';
    renderFx();
  }
}

async function initFaceless() {
  const box = $('#fxCard');
  if (!box || FX.started) return;
  FX.started = true;
  listen('faceless-changed', (e) => {
    if (e.payload === FX.id && !FX.busy) fxLoad(FX.id);
  });
  listen('jobs-changed', () => {
    if (FX.id && FX.step >= 4 && !FX.busy) fxLoad(FX.id);
  });
  // A channel renamed on YouTube: later redraws use the new name (the names on screen are already patched).
  window.addEventListener('aiyt-channels', (e) => {
    const names = new Map(arr(e.detail).map((c) => [c.id, c.title]));
    FX.list.forEach((c) => names.get(c.id) && (c.title = names.get(c.id)));
    if (!FX.id) renderFx(); // the channel picker shows the new names
  });
  await fxRefreshList();
  const open = sessionStorage.getItem('aiyt-faceless');
  if (open && FX.list.some((c) => c.id === open)) await fxLoad(open);
  renderFx();
}

async function fxRefreshList() {
  FX.list = arr(await call('faceless_list', {}, { quiet: true }).catch(() => []));
}

async function fxLoad(id) {
  const v = await call('faceless_get', { channelId: id }, { quiet: true }).catch(() => null);
  if (!v || v.channelId !== id) return;
  FX.id = id;
  FX.p = v;
  if (!v.status || v.status === 'canceled') sessionStorage.removeItem('aiyt-faceless');
  else sessionStorage.setItem('aiyt-faceless', id);
  if (FX.step === 0 && v.status === 'applied') FX.step = v.pilotStarted ? 7 : 6;
  renderFx();
}

function fxClose() {
  FX.id = '';
  FX.p = null;
  FX.step = 0;
  FX.cancelArm = false;
  sessionStorage.removeItem('aiyt-faceless');
  renderFx();
}

const fxTime = (t) => (t >= 3600 ? `${Math.floor(t / 3600)}:${String(Math.floor((t % 3600) / 60)).padStart(2, '0')}:${String(Math.round(t % 60)).padStart(2, '0')}` : mmss(t));
// The channel's name as YouTube has it now (the linked list follows renames), else the name it had when the project began.
const fxTitle = () => (FX.list.find((c) => c.id === FX.id) || {}).title || (FX.p && FX.p.channelTitle) || FX.id;
// Marked with its channel id, so a rename on YouTube updates it in place (app.js) without redrawing the wizard.
const fxName = () => `<span data-chan-name="${esc(FX.id)}">${esc(fxTitle())}</span>`;
const fxBadge = (st) => `<span class="badge ${st === 'applied' ? 'good' : st === 'canceled' ? 'bad' : 'draft'}">${esc(fxStatusName[st] || 'Not started')}</span>`;
const fxDisabled = () => (FX.busy ? 'disabled' : '');

function renderFx() {
  const box = $('#fxCard');
  if (!box) return;
  if (box.contains(document.activeElement) && document.activeElement.matches('input, textarea, select') && !FX.busy) return; // never redraw under a box you are typing in
  const p = FX.p;
  if (!FX.id || !p) {
    const sel = settings.active_channel;
    setHTML(box, `
      <div class="fx-intro">
        <div><h3>Convert selected channel to Faceless VOD Creator</h3>
          <p class="note">Turns one of your channels into a faceless Shorts channel cut from footage you're cleared to use. It stays a saved draft until you apply it, and it never touches your other channels or your old uploads.</p></div>
        <div class="fx-pick">
          <label class="lbl" for="fxChan">Channel</label>
          <div class="row"><select id="fxChan">${FX.list.length ? FX.list.map((c) => `<option value="${esc(c.id)}" ${c.id === sel ? 'selected' : ''}>${esc(c.title || c.id)}${c.status && c.status !== 'canceled' ? ` · ${esc(fxStatusName[c.status])}` : ''}</option>`).join('') : '<option value="">No channel linked</option>'}</select>
          <button class="primary" id="fxStart" ${FX.list.length ? '' : 'disabled'}>Start conversion</button></div>
        </div>
      </div>`);
    $('#fxStart').onclick = fxStart;
    return;
  }
  const done = fxDone(p);
  const other = settings.active_channel && settings.active_channel !== FX.id;
  // Unchanged (a live event with nothing new for this project): left as it is, so open notes and focus stay.
  setHTML(box, `
    <div class="fx-lock" role="group" aria-label="Locked channel">
      ${fxIcon.lock}
      <div class="fx-lock-id"><b>${fxName()}</b><span class="muted">${esc(p.handle || 'no handle')}</span>
        <code title="The verified YouTube channel id this project is locked to">${esc(FX.id)}</code>
        <span class="fx-ver ${p.verifiedAt ? 'on' : ''}">${p.verifiedAt ? 'Verified with YouTube' : 'Not verified yet'}</span></div>
      ${fxBadge(p.status)}
      <div class="fx-lock-acts">
        ${p.status === 'draft' ? `<button class="ghost small ${FX.cancelArm ? 'danger' : ''}" id="fxCancel">${FX.cancelArm ? 'Confirm: cancel this draft' : 'Cancel conversion'}</button>` : ''}
        <button class="ghost small" id="fxClose">Close</button>
      </div>
    </div>
    ${other ? `<p class="note fx-other">The app is on another channel now. This project stays on ${fxName()} (${esc(FX.id)}).</p>` : ''}
    ${p.status === 'canceled' ? '<p class="note">This conversion was canceled: nothing of it was applied. Start again from the channel picker.</p>' : ''}
    <ol class="fx-steps" aria-label="Steps">${FX_STEPS.map((s, i) => `<li><button data-fxstep="${i}" class="${i === FX.step ? 'sel' : ''}" ${i === FX.step ? 'aria-current="step"' : ''}>
      <span class="fx-dot ${done[i] ? 'on' : ''}">${done[i] ? fxIcon.check : i + 1}</span>${esc(s)}</button></li>`).join('')}</ol>
    ${FX.busy ? `<p class="fx-busy" role="status"><span class="pulse"></span>${esc(FX.busy)}… <span class="muted">see the log for progress</span></p>` : ''}
    <div class="fx-body" id="fxBody">${fxStep(p)}</div>`);
  $('#fxClose').onclick = fxClose;
  if ($('#fxCancel')) $('#fxCancel').onclick = fxCancel;
  $$('[data-fxstep]', box).forEach((b) => (b.onclick = () => {
    FX.step = +b.dataset.fxstep;
    renderFx();
  }));
  fxBind(p);
}

function fxDone(p) {
  const plan = arr(p.pilotPlan);
  return [!!p.verifiedAt, arr(p.sources).some((s) => s.cleared), !!(p.scorecard && p.scorecard.options), !!p.direction, plan.length > 0, p.status === 'applied', !!p.pilotStarted, !!p.mode];
}

function fxStep(p) {
  return [fxStepChannel, fxStepSources, fxStepRank, fxStepDirection, fxStepDrafts, fxStepReview, fxStepPilot, fxStepPublish][FX.step](p);
}

function fxNav(next, label) {
  return `<div class="row end">${FX.step > 0 ? '<button class="ghost" data-fxgo="-1">Back</button>' : ''}${next ? `<button class="primary" data-fxgo="1">${esc(label || 'Next')}</button>` : ''}</div>`;
}

/* 1 · channel: who it is, and what already runs on it */
function fxStepChannel(p) {
  const ex = p.existing || {};
  const autos = arr(ex.automations);
  const sch = arr(ex.schedules);
  return `
    <div class="ap-cols">
      <section><h3>Existing automations</h3>
        <p class="muted small">Nothing is paused, kept or switched on for you. Pause what should stop; everything else keeps running as it is.</p>
        <table class="ap-table fx-autos"><tbody>${autos.map((a) => `<tr><td><span class="ap-dot ${a.on ? 'on' : 'off'}"></span></td><td><b>${esc(a.label)}</b><div class="muted small">${esc(a.detail || '')}</div></td>
          <td class="num">${a.on ? (a.key === 'auto_publish' ? '<span class="muted small">On</span>' : `<button class="small" data-fxpause="${esc(a.key)}" ${fxDisabled()}>Pause</button>`) : '<span class="muted small">Off</span>'}</td></tr>`).join('')}</tbody></table>
      </section>
      <section><h3>Future schedules</h3>
        <p class="muted small">Uploads already scheduled or queued on this channel. They are never removed, unlisted or replaced from here.</p>
        ${sch.length ? `<ol class="ap-plan fx-schedules">${sch.map((s) => `<li class="ap-slot st-scheduled"><time>${s.publishAt ? esc(fmt(new Date(s.publishAt))) : '—'}</time><span class="ap-arm">${s.queued ? 'Queued' : 'Scheduled'}</span><span class="ap-slot-title">${esc(s.title || s.id)}</span><span></span></li>`).join('')}</ol>` : '<p class="muted small">Nothing scheduled.</p>'}
      </section>
    </div>
    ${fxNav(true)}`;
}

/* 2 · sources and style references */
function fxStepSources(p) {
  const src = arr(p.sources);
  const w = p.watch || {};
  const refs = arr(p.references);
  const st = p.style || null;
  const rightsSel = (id, v, watch) => `<select id="${id}">${FX_RIGHTS.filter(([k]) => !watch || k === 'own' || k === 'authorized').map(([k, t]) => `<option value="${k}" ${k === v ? 'selected' : ''}>${esc(t)}</option>`).join('')}</select>`;
  const chans = FX.list.map((c) => `<option value="${esc(c.id)}" ${c.id === p.ownChannel ? 'selected' : ''}>${esc(c.title || c.id)}</option>`).join('');
  return `
    <div class="ap-cols">
      <section aria-labelledby="fxSrcH"><h3 id="fxSrcH">Source library</h3>
        <p class="muted small">Only footage you may use becomes Shorts: your own recordings, official exports of your uploads, files from a creator who authorized you, or your own and CC BY videos. A pasted third-party link only identifies a source until you pair it with a cleared file.</p>
        <div class="fx-form">
          <div class="seg small" id="fxKind"><button data-k="file" class="active">File</button><button data-k="url">Link</button></div>
          <input id="fxPath" class="grow" placeholder="Path to a video file on this computer" />
          <div class="grid2">
            <div><label class="lbl" for="fxRights">Rights</label>${rightsSel('fxRights', 'own')}</div>
            <div><label class="lbl" for="fxGenre">Game / genre</label><input id="fxGenre" placeholder="e.g. Minecraft" /></div>
          </div>
          <div id="fxByRow" class="hidden"><label class="lbl" for="fxBy">Authorized by <span class="hint">who, and where they agreed</span></label><input id="fxBy" placeholder="e.g. Streamer X, Discord message 3 May" /></div>
          <div class="row end"><button class="primary" id="fxAddSrc" ${fxDisabled()}>Add source</button></div>
        </div>
        ${src.length ? `<table class="ap-table"><thead><tr><th>Source</th><th>Rights</th><th>Status</th><th></th></tr></thead><tbody>${src.map((s) => `<tr>
          <td><b>${esc(s.title || s.pathOrUrl)}</b><div class="muted small">${esc(s.genre || 'no genre')} · ${s.kind === 'file' ? 'file' : 'link'}${s.duration ? ` · ${fxTime(s.duration)}` : ''}${s.from && s.from !== 'you' ? ` · ${esc({ watch: 'watched folder', own_channel: 'your streams', ccby_search: 'CC BY search' }[s.from] || s.from)}` : ''}</div></td>
          <td class="small" title="${esc((FX_RIGHTS.find((r) => r[0] === s.rights) || ['', s.rights])[1])}">${esc(fxRightsShort[s.rights] || s.rights)}${s.authorizedBy ? `<div class="muted small">by ${esc(s.authorizedBy)}</div>` : ''}</td>
          <td>${s.cleared ? '<span class="badge good">Cleared</span>' : `<span class="badge mid" title="${esc(s.note)}">Needs a cleared file</span><div class="muted small">${esc(s.note)}</div>`}</td>
          <td class="num"><button class="ghost small" data-fxrmsrc="${esc(s.id)}" aria-label="Remove">Remove</button></td></tr>`).join('')}</tbody></table>` : '<p class="muted small">No sources yet.</p>'}
        <details class="ap-more" ${w.path ? 'open' : ''}><summary>Watched folder <span class="muted small">for Fully automatic</span></summary>
          <p class="muted small">New video files dropped in this folder become sources with the rights you pick here.</p>
          <div class="grid2"><div><label class="lbl" for="fxWPath">${fxIcon.folder} Folder</label><input id="fxWPath" value="${esc(w.path || '')}" placeholder="e.g. /Users/you/Movies/Streams" /></div>
            <div><label class="lbl" for="fxWRights">Rights for its files</label>${rightsSel('fxWRights', w.rights || 'own', true)}</div>
            <div><label class="lbl" for="fxWBy">Authorized by <span class="hint">authorized files only</span></label><input id="fxWBy" value="${esc(w.authorizedBy || '')}" /></div>
            <div><label class="lbl" for="fxWGenre">Game / genre</label><input id="fxWGenre" value="${esc(w.genre || '')}" /></div></div>
          <div class="row end">${w.path ? '<button class="ghost" id="fxWOff">Stop watching</button>' : ''}<button id="fxWSave" ${fxDisabled()}>Watch this folder</button></div>
          <label class="lbl" for="fxOwn">Your streams channel <span class="hint">its new long uploads become own footage</span></label>
          <select id="fxOwn"><option value="">None</option>${chans}</select>
        </details>
      </section>
      <section aria-labelledby="fxRefH"><h3 id="fxRefH">Style references</h3>
        <p class="muted small">Examples to learn the editing from: first-second hook, pace, layout, caption density, payoff timing. They are never used as footage, and scripts, voices, logos and graphics are never copied.</p>
        <div class="fx-form">
          <input id="fxRefUrl" placeholder="Link to the example" />
          <textarea id="fxRefNotes" rows="2" placeholder="What works in it, in your words"></textarea>
          <input id="fxRefMedia" placeholder="Optional: your own copy of it, for local analysis" />
          <div class="row end"><button id="fxAddRef" ${fxDisabled()}>Add reference</button><button class="primary" id="fxStyle" ${fxDisabled()}>Distill the style</button></div>
        </div>
        ${refs.length ? `<ul class="fx-list">${refs.map((r) => `<li><div><b>${esc(r.url || r.media)}</b>${r.notes ? `<div class="muted small">${esc(r.notes)}</div>` : ''}
          ${r.measured && r.measured.cutsPerMin != null ? `<div class="muted small">${esc(r.measured.cutsPerMin)} cuts a minute${r.measured.firstCut != null ? ` · first cut at ${esc(r.measured.firstCut)} s` : ''}${r.measured.captionsPerMin != null ? ` · ${esc(r.measured.captionsPerMin)} caption lines a minute` : ''}</div>` : ''}</div>
          <span class="badge ${r.status === 'available' ? 'good' : r.status === 'unavailable' ? 'bad' : r.status === 'notes' ? 'mid' : ''}" title="${esc(r.reason || '')}">${esc({ available: 'Read', notes: 'Notes only', unavailable: 'Unavailable', pending: 'Not read yet' }[r.status] || r.status)}</span>
          <button class="ghost small" data-fxrmref="${esc(r.id)}">Remove</button></li>`).join('')}</ul>` : '<p class="muted small">No references: the house style is used.</p>'}
        ${st ? `<h3>Style profile</h3><dl class="fx-dl">${[['First second', st.hook], ['Pace', st.pace], ['Layouts', arr(st.layouts).join(', ')], ['Captions', st.captionDensity], ['Payoff', st.payoffTiming]].map(([k, v]) => `<dt>${k}</dt><dd>${esc(v || '—')}</dd>`).join('')}</dl><p class="muted small">${esc(st.note || '')}${arr(st.unavailable).length ? ` · unavailable: ${arr(st.unavailable).map(esc).join(', ')}` : ''}</p>` : ''}
      </section>
    </div>
    ${fxNav(true)}`;
}

/* 3 · genre and format scorecard */
function fxStepRank(p) {
  const card = p.scorecard && p.scorecard.options ? p.scorecard : null;
  const rows = card ? arr(card.options) : [];
  const bar = (n) => `<span class="ap-bar fx-bar" title="${n}/100"><i style="width:${Math.max(0, Math.min(100, n))}%"></i></span>`;
  const ask = FX.ranked || [{}, {}, {}];
  return `
    <p class="muted small">Up to 5 options, each a game or source genre plus a Shorts format. Leave them empty and the writer suggests some from your sources. Options without enough cleared footage for a 5-Short pilot stay blocked, however popular. Public searches cost 100 quota units each: at most 3 per ranking, kept for a day.</p>
    <div class="fx-opts">${ask.map((o, i) => `<div class="grid2"><input data-fxog="${i}" value="${esc(o.genre || '')}" placeholder="Genre, e.g. Minecraft" aria-label="Genre ${i + 1}" /><input data-fxof="${i}" value="${esc(o.format || '')}" placeholder="Format, e.g. mechanic breakdown" aria-label="Format ${i + 1}" /></div>`).join('')}</div>
    <div class="row between"><button class="ghost small" id="fxMoreOpt" ${ask.length >= 5 ? 'disabled' : ''}>Add an option</button><button class="primary" id="fxRank" ${fxDisabled()}>Rank options</button></div>
    ${card ? `
      <p class="fx-rec ${card.kind === 'pilot' ? 'pilot' : ''}">${esc(card.recommendation)}</p>
      <table class="ap-table fx-score"><thead><tr><th>Option</th><th>Status</th><th class="num">Score</th><th>Demand</th><th>Fit</th><th>Footage</th><th>Commentary</th><th>Mac</th><th>Confidence</th><th></th></tr></thead>
      <tbody>${rows.map((r, i) => `<tr class="${r.status === 'blocked' ? 'fx-blocked' : ''}">
        <td><span class="ap-arm">${esc(r.genre)}</span> <span class="ap-arm variant">${esc(r.format)}</span></td>
        <td>${r.status === 'blocked' ? '<span class="badge bad">Blocked</span>' : '<span class="badge good">Eligible</span>'}</td>
        <td class="num"><b>${esc(r.total)}</b></td>
        ${['demand', 'audienceFit', 'footage', 'commentary', 'mac'].map((k) => `<td>${bar(+r.scores[k] || 0)}</td>`).join('')}
        <td class="small">${esc(r.confidence)}</td>
        <td class="num">${r.status === 'eligible' ? `<button class="small" data-fxpick="${i}">Pick</button>` : ''}</td></tr>
        <tr class="fx-why"><td colspan="10"><p>${arr(r.reasons).map(esc).join(' · ')}</p>
          <p class="muted small">Sample: ${esc(r.sample.own)} of your Shorts (${esc(r.sample.ownInGenre)} in this genre), ${esc(r.sample.public)} public examples · ${esc(r.window.own || 'no own data')}${r.window.public ? ` · ${esc(r.window.public)}` : ''}${arr(r.missing).length ? ` · missing: ${arr(r.missing).map(esc).join('; ')}` : ''}</p></td></tr>`).join('')}</tbody></table>
      <p class="muted small">Fit and demand are estimates, not a forecast of views or income.</p>` : ''}
    ${fxNav(!!p.direction)}`;
}

/* 4 · direction */
function fxStepDirection(p) {
  const d = p.direction || {};
  const locked = p.status !== 'draft';
  return `
    <div class="grid3">
      <div><label class="lbl" for="fxDG">Genre</label><input id="fxDG" value="${esc(d.genre || '')}" ${locked ? 'disabled' : ''} /></div>
      <div><label class="lbl" for="fxDF">Format</label><input id="fxDF" value="${esc(d.format || '')}" ${locked ? 'disabled' : ''} /></div>
      <div><label class="lbl" for="fxFit">Fit threshold <span class="hint">nothing below it is made</span></label><input id="fxFit" type="number" min="40" max="95" value="${esc(p.fitThreshold)}" /></div>
    </div>
    <label class="lbl" for="fxDN">Notes for the cuts and commentary</label><textarea id="fxDN" rows="2" ${locked ? 'disabled' : ''}>${esc(d.notes || '')}</textarea>
    <div class="grid2">
      <div><label class="lbl">Clip length</label><div class="seg" id="fxLen">${FX_LENGTHS.map(([k, t]) => `<button data-v="${k}" class="${p.length === k ? 'active' : ''}">${t}</button>`).join('')}</div>
        ${p.length === '60-90' ? '<p class="note">Over 60 seconds, YouTube applies extra copyright checks to Shorts with third-party material. Use it only when the moment needs it.</p>' : ''}</div>
      <div><label class="lbl">Layout</label><div class="seg" id="fxLay">${[['crop', 'Crop'], ['blur', 'Blur fill'], ['split', 'Split']].map(([k, t]) => `<button data-v="${k}" class="${p.layout === k ? 'active' : ''}">${t}</button>`).join('')}</div></div>
    </div>
    <p class="muted small">Faceless by default: gameplay and HUD stay legible, with room for a host voiceover.</p>
    <div class="row end">${FX.step > 0 ? '<button class="ghost" data-fxgo="-1">Back</button>' : ''}<button class="primary" id="fxDSave" ${fxDisabled()}>Save direction</button></div>`;
}

/* 5 · brand kit (Agent C) and the three preview drafts */
function fxStepDrafts(p) {
  const plan = arr(p.pilotPlan);
  const jobs = arr(p.previewJobs);
  return `
    <div class="ap-cols">
      <section><h3>Brand concepts</h3><div id="fxConcepts" class="fx-mount">${window.BrandConvert ? '' : '<p class="muted small">Brand step not merged yet.</p>'}</div></section>
      <section><h3>Preview Shorts</h3>
        <p class="muted small">Three drafts from the best moments in your cleared footage, and the five-Short pilot queue. Nothing below the fit threshold, and nothing with a rights or review flag, is made.</p>
        <div class="row end"><button class="primary" id="fxDrafts" ${fxDisabled()} ${p.status !== 'draft' ? 'disabled' : ''}>${plan.length ? 'Make drafts again' : 'Make 3 preview drafts'}</button></div>
        ${arr(p.notes).map((n) => `<p class="note">${esc(n)}</p>`).join('')}
        ${plan.length ? `<h3>Pilot queue</h3><ol class="ap-plan">${plan.map((k, i) => {
          const j = jobs.find((x) => x.id === k.job);
          return `<li class="fx-pickrow"><div class="ap-slot"><time>${fxTime(k.start)}</time><span class="ap-arm ${i < 3 ? 'hit' : ''}">${i < 3 ? 'Preview' : 'Pilot'}</span>
            <span class="ap-slot-title">${esc(fxSourceTitle(p, k.source))} · ${fxTime(k.start)}–${fxTime(k.end)}</span><span class="ap-slot-status">fit ${Math.round(k.fit)}${j ? ` · ${esc(fxStateName[j.state] || j.state)}` : ''}</span></div>
            <div class="fx-chips">${arr(k.evidence).concat(arr(k.reasons)).slice(0, 6).map((e) => `<span class="ap-arm">${esc(typeof e === 'string' ? e : e.label || e.kind || JSON.stringify(e))}</span>`).join('')}</div>
            ${k.cut && typeof k.cut === 'string' ? `<p class="muted small">Cut: ${esc(k.cut)}</p>` : ''}
            ${arr(k.commentary).length ? `<p class="muted small">Original commentary: ${arr(k.commentary).map((c) => (typeof c === 'string' ? esc(c) : c.line ? esc(c.line) : `at ${fxTime(+c.at || 0)}${c.say || c.idea ? ` (${esc(c.say || c.idea)})` : ''}`)).join(' · ')}${arr(k.commentary).some((c) => c && c.at != null && !c.line) ? ' <span>· lines are written when it is made</span>' : ''}</p>` : ''}</li>`;
        }).join('')}</ol>` : ''}
      </section>
    </div>
    ${fxNav(plan.length > 0)}`;
}

function fxSourceTitle(p, path) {
  const s = arr(p.sources).find((x) => x.pathOrUrl === path);
  return (s && s.title) || path;
}

/* 6 · review and apply */
function fxStepReview(p) {
  const d = p.direction || {};
  const br = p.brandReport;
  return `
    <div id="fxReview" class="fx-mount">${window.BrandConvert ? (p.conceptId ? '' : '<p class="muted small">Pick a brand concept in the previous step to see the before and after.</p>') : '<p class="muted small">Brand step not merged yet.</p>'}</div>
    ${br && br.ok === false ? '<p class="note err">The brand update reported a failure: publishing and automation stay off. Roll it back or fix it in the brand review above.</p>' : ''}
    <h3>Conversion</h3>
    <dl class="fx-dl"><dt>Channel</dt><dd>${fxName()} · ${esc(p.handle || '')} · <code>${esc(FX.id)}</code></dd>
      <dt>Direction</dt><dd>${esc(d.genre || '—')} + ${esc(d.format || '—')}</dd>
      <dt>Sources</dt><dd>${arr(p.sources).filter((s) => s.cleared).length} cleared, ${arr(p.sources).filter((s) => !s.cleared).length} identify only</dd>
      <dt>Pilot</dt><dd>${arr(p.pilotPlan).length} Short(s) planned, ${arr(p.previews).length} preview(s) made</dd>
      <dt>Status</dt><dd>${fxBadge(p.status)}</dd></dl>
    ${p.status === 'draft' ? `
      <label class="row fx-confirm"><input type="checkbox" id="fxOk" /> <span>Apply this conversion to <b>${fxName()}</b> (<code>${esc(FX.id)}</code>) only</span></label>
      <div class="row end"><button class="ghost" data-fxgo="-1">Back</button><button class="primary" id="fxApply" disabled>Apply conversion</button></div>`
      : fxNav(true)}`;
}

/* 7 · pilot */
function fxStepPilot(p) {
  const jobs = arr(p.pilotJobs);
  return `
    <p class="muted small">Makes the approved pilot (up to 5 Shorts) for this channel. Each one waits for your approval before it uploads. If YouTube's daily upload limit is reached, approved Shorts wait in the upload queue and post by themselves once the cooldown ends.</p>
    ${p.status !== 'applied' ? '<p class="note">Apply the conversion first.</p>' : p.pilotStarted ? '' : `<div class="row end"><button class="primary" id="fxPilot" ${fxDisabled()}>Start the approved pilot</button></div>`}
    ${jobs.length ? `<ol class="ap-plan fx-pilot">${jobs.map((j) => `<li class="ap-slot st-${esc(j.state === 'live' || j.state === 'scheduled' ? 'live' : j.state === 'cooldown' ? 'making' : '')}"><span class="ap-arm ${j.state === 'cooldown' ? 'test' : j.state === 'scheduled' || j.state === 'live' ? 'hit' : ''}" title="${esc(fxStateName[j.state] || j.state)}">${esc(fxStateShort[j.state] || j.state)}</span>
      <span class="ap-slot-title">${esc(j.title || j.id)}<div class="muted small">${esc(j.detail || '')}</div></span>
      <span>${j.state === 'approve' ? `<button class="small primary" data-fxapprove="${esc(j.id)}" ${fxDisabled()}>Approve upload</button>` : ''}</span></li>`).join('')}</ol>` : ''}
    ${fxNav(!!p.pilotStarted)}`;
}

/* 8 · publishing: Fully automatic first, Manual second; scheduled publishing on its own */
function fxStepPublish(p) {
  const ready = p.status === 'applied' && p.pilotStarted;
  const brandFail = p.brandReport && p.brandReport.ok === false;
  const ev = p.evaluation;
  const dis = !ready || brandFail ? 'disabled' : '';
  return `
    ${!ready ? '<p class="note">Start the approved pilot first. These are separate opt-ins after it.</p>' : ''}
    ${brandFail ? '<p class="note err">The brand update reported a failure, so publishing and automation stay off.</p>' : ''}
    <div class="fx-modes" role="radiogroup" aria-label="How this channel runs">
      <button class="fx-mode main ${p.mode === 'auto' ? 'sel' : ''}" data-fxmode="auto" role="radio" aria-checked="${p.mode === 'auto'}" ${dis}>
        <b>Fully automatic</b><span>The autopilot runs this channel only: in its making hours it picks up new cleared footage (watched folder, your streams, CC BY for ${esc((p.direction || {}).genre || 'the genre')}), makes the best moments above the fit threshold, and schedules them in the posting hours. Nothing is padded with filler.</span></button>
      <button class="fx-mode ${p.mode === 'manual' ? 'sel' : ''}" data-fxmode="manual" role="radio" aria-checked="${p.mode === 'manual'}" ${dis}>
        <b>Manual</b><span>You make Shorts when you want and approve every upload. Switch back to Fully automatic any time.</span></button>
    </div>
    <label class="row fx-sched"><label class="switch"><input type="checkbox" id="fxSched" ${p.scheduled ? 'checked' : ''} ${dis} aria-label="Scheduled publishing" /><span></span></label>
      <span><b>Scheduled publishing</b><span class="muted small"> · approved Shorts are scheduled in the posting hours instead of going live at once</span></span></label>
    <p class="muted small">Fully automatic follows the channel's own autopilot settings on this computer: its switch, shorts a day, making and posting hours, and the count of what is already waiting on YouTube (shared with any other computer posting to it). When YouTube's daily upload limit is hit, Shorts wait in the upload queue and post after the cooldown.</p>
    ${p.mode === 'auto' ? `<p class="muted small">Change the shorts a day and hours on the <a data-fxgoto="autopilot">Autopilot</a> page.</p>` : ''}
    <section class="ap-more"><h3>Pilot results</h3>
      <p class="muted small">After the 5 pilot Shorts have 7 days of data: first-7-day engaged views, retention and subscribers per 1,000 engaged views, against your earlier Shorts. Advice only: nothing is rebranded.</p>
      <div class="row end"><button id="fxEval" ${fxDisabled()} ${p.pilotStarted ? '' : 'disabled'}>Compare the pilot</button></div>
      ${ev ? `<p class="fx-rec"><b>${esc({ keep: 'Keep', adjust: 'Adjust', switch: 'Switch', wait: 'Not yet' }[ev.verdict] || ev.verdict)}</b>${ev.advice ? `: ${esc(ev.advice)}` : ''}</p><ul class="ap-learn">${arr(ev.reasons).map((r) => `<li>${esc(r)}</li>`).join('')}</ul>` : ''}
    </section>
    ${fxNav(false)}`;
}

function fxBind(p) {
  const body = $('#fxBody');
  $$('[data-fxgo]', body).forEach((b) => (b.onclick = () => {
    FX.step = Math.max(0, Math.min(FX_STEPS.length - 1, FX.step + +b.dataset.fxgo));
    renderFx();
  }));
  $$('[data-fxgoto]', body).forEach((b) => (b.onclick = () => show(b.dataset.fxgoto)));
  $$('[data-fxpause]', body).forEach((b) => (b.onclick = async () => {
    await fxCall('faceless_pause', { what: b.dataset.fxpause }).catch(() => {});
    await fxLoad(FX.id);
  }));
  // sources
  let kind = 'file';
  $$('#fxKind button', body).forEach((b) => (b.onclick = () => {
    kind = b.dataset.k;
    $$('#fxKind button', body).forEach((x) => x.classList.toggle('active', x === b));
    $('#fxPath').placeholder = kind === 'file' ? 'Path to a video file on this computer' : 'YouTube link: your own video, a CC BY video, or one that only identifies the source';
  }));
  if ($('#fxRights')) $('#fxRights').onchange = (e) => $('#fxByRow').classList.toggle('hidden', e.target.value !== 'authorized');
  if ($('#fxAddSrc')) $('#fxAddSrc').onclick = () => fxCall('faceless_source_add', { source: { kind, pathOrUrl: $('#fxPath').value.trim(), rights: $('#fxRights').value, authorizedBy: $('#fxBy').value.trim(), genre: $('#fxGenre').value.trim(), title: '' } }).then(() => toast('Source added')).catch(() => {});
  $$('[data-fxrmsrc]', body).forEach((b) => (b.onclick = () => fxCall('faceless_source_remove', { sourceId: b.dataset.fxrmsrc }).catch(() => {})));
  if ($('#fxWSave')) $('#fxWSave').onclick = () => fxCall('faceless_watch', { path: $('#fxWPath').value.trim(), rights: $('#fxWRights').value, authorizedBy: $('#fxWBy').value.trim(), genre: $('#fxWGenre').value.trim() }).then((v) => toast(`Watching the folder${v && v.added ? `: ${v.added} new file(s) added` : ''}`)).catch(() => {});
  if ($('#fxWOff')) $('#fxWOff').onclick = () => fxCall('faceless_watch', { path: '', rights: '', authorizedBy: '', genre: '' }).catch(() => {});
  if ($('#fxOwn')) $('#fxOwn').onchange = (e) => fxCall('faceless_set', { patch: { ownChannel: e.target.value } }).catch(() => {});
  if ($('#fxAddRef')) $('#fxAddRef').onclick = () => fxCall('faceless_reference_add', { url: $('#fxRefUrl').value.trim(), notes: $('#fxRefNotes').value.trim(), media: $('#fxRefMedia').value.trim() }).catch(() => {});
  $$('[data-fxrmref]', body).forEach((b) => (b.onclick = () => fxCall('faceless_reference_remove', { referenceId: b.dataset.fxrmref }).catch(() => {})));
  if ($('#fxStyle')) $('#fxStyle').onclick = () => fxCall('faceless_style', {}, 'Reading the references').catch(() => {});
  // rank
  const readOpts = () => (FX.ranked || [{}, {}, {}]).map((_, i) => ({ genre: ($(`[data-fxog="${i}"]`) || {}).value || '', format: ($(`[data-fxof="${i}"]`) || {}).value || '' }));
  if ($('#fxMoreOpt')) $('#fxMoreOpt').onclick = () => {
    FX.ranked = readOpts().concat([{}]).slice(0, 5);
    renderFx();
  };
  if ($('#fxRank')) $('#fxRank').onclick = () => {
    FX.ranked = readOpts();
    const options = FX.ranked.filter((o) => o.genre.trim() && o.format.trim());
    fxCall('faceless_rank', { options: options.length ? options : null }, 'Ranking genres and formats').catch(() => {});
  };
  $$('[data-fxpick]', body).forEach((b) => (b.onclick = async () => {
    const r = arr(p.scorecard.options)[+b.dataset.fxpick];
    if (!r || r.status !== 'eligible') return;
    await fxCall('faceless_set', { patch: { direction: { genre: r.genre, format: r.format, notes: r.notes || '' } } }).catch(() => {});
    FX.step = 3;
    renderFx();
  }));
  // direction
  const seg = (sel, key) => $$(`${sel} button`, body).forEach((b) => (b.onclick = () => fxCall('faceless_set', { patch: { [key]: b.dataset.v } }).catch(() => {})));
  seg('#fxLen', 'length');
  seg('#fxLay', 'layout');
  if ($('#fxDSave')) $('#fxDSave').onclick = async () => {
    const patch = { fitThreshold: +$('#fxFit').value || 60 };
    if (p.status === 'draft') patch.direction = { genre: $('#fxDG').value.trim(), format: $('#fxDF').value.trim(), notes: $('#fxDN').value.trim() };
    await fxCall('faceless_set', { patch }).then(() => {
      FX.step = 4;
    }).catch(() => {});
    renderFx();
  };
  // brand + drafts
  if ($('#fxDrafts')) $('#fxDrafts').onclick = () => fxCall('faceless_drafts', {}, 'Analyzing sources and making preview drafts').catch(() => {});
  const lockedId = FX.id;
  if ($('#fxConcepts') && window.BrandConvert && p.direction) {
    window.BrandConvert.mountConcepts($('#fxConcepts'), { channelId: lockedId, direction: { genre: p.direction.genre, format: p.direction.format, notes: p.direction.notes || '' },
      onPick: (conceptId) => {
        if (FX.id !== lockedId) return;
        fxCall('faceless_set', { patch: { conceptId } }).catch(() => {});
      } });
  }
  if ($('#fxReview') && window.BrandConvert && p.conceptId) {
    window.BrandConvert.mountReview($('#fxReview'), { channelId: lockedId, conceptId: p.conceptId,
      onApplied: (report) => {
        if (FX.id !== lockedId || (report && report.channelId && report.channelId !== lockedId)) return;
        fxCall('faceless_brand_report', { report: report || { ok: false } }).catch(() => {});
      } });
  }
  // apply
  if ($('#fxOk')) $('#fxOk').onchange = (e) => ($('#fxApply').disabled = !e.target.checked || !!FX.busy);
  if ($('#fxApply')) $('#fxApply').onclick = () => fxCall('faceless_apply', { confirmChannelId: lockedId }, 'Applying the conversion').then(() => {
    FX.step = 6;
    toast('Conversion applied');
  }).catch(() => {});
  // pilot
  if ($('#fxPilot')) $('#fxPilot').onclick = () => fxCall('faceless_pilot_start', { confirmChannelId: lockedId }, 'Making the pilot').catch(() => {});
  $$('[data-fxapprove]', body).forEach((b) => (b.onclick = () => fxCall('faceless_approve', { jobId: b.dataset.fxapprove }, 'Uploading').catch(() => {})));
  // publishing
  $$('[data-fxmode]', body).forEach((b) => (b.onclick = () => fxCall('faceless_mode', { mode: b.dataset.fxmode, scheduled: !!($('#fxSched') && $('#fxSched').checked), confirmChannelId: lockedId })
    .then(() => toast(b.dataset.fxmode === 'auto' ? 'Fully automatic is on for this channel' : 'Manual: you approve every upload')).catch(() => {})));
  if ($('#fxSched')) $('#fxSched').onchange = (e) => fxCall('faceless_mode', { mode: p.mode || 'manual', scheduled: e.target.checked, confirmChannelId: lockedId }).catch(() => renderFx());
  if ($('#fxEval')) $('#fxEval').onclick = () => fxCall('faceless_evaluate', {}, 'Comparing the pilot').catch(() => {});
}

async function fxStart() {
  const id = $('#fxChan').value;
  if (!id) return;
  FX.id = id;
  FX.busy = 'Verifying the channel with YouTube';
  renderFx();
  try {
    const v = await call('faceless_start', { channelId: id });
    if (!v || v.channelId !== id) throw 'unexpected answer';
    FX.p = v;
    FX.step = 0;
    sessionStorage.setItem('aiyt-faceless', id);
    await fxRefreshList();
  } catch {
    FX.id = '';
    FX.p = null;
  } finally {
    FX.busy = '';
    renderFx();
  }
}

async function fxCancel() {
  if (!FX.cancelArm) {
    FX.cancelArm = true;
    renderFx();
    setTimeout(() => {
      FX.cancelArm = false;
      renderFx();
    }, 6000);
    return;
  }
  FX.cancelArm = false;
  const ok = await fxCall('faceless_cancel').then(() => true, () => false);
  if (!ok) return;
  toast('Conversion canceled: nothing was applied');
  fxClose();
  await fxRefreshList();
  renderFx();
}

// The app may have finished starting before this script loaded.
if (window.appReady) initFaceless();
