/* Channel-locked brand review. Invoke through app.js so remote routing and error handling stay shared. */
(() => {
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  const invoke = (cmd, args) => call(cmd, args);
  const image = (src, alt, cls = '') => src ? `<img class="${cls}" src="${esc(src)}" alt="${esc(alt)}">` : '<span class="bc-muted">No saved image</span>';
  const banner = c => `<div class="bc-banner">${image(c.bannerPreview, 'Full 2560 by 1440 banner')}<div class="bc-safe"><span>1546 × 423 safe area</span></div></div><div class="bc-crops"><div><span class="bc-label">Desktop crop</span><div class="bc-desktop">${image(c.bannerPreview, 'Desktop banner crop')}</div></div><div><span class="bc-label">Mobile crop</span><div class="bc-mobile">${image(c.bannerPreview, 'Mobile banner safe area')}</div></div></div>`;
  const text = c => `<h3>${esc(c.names?.[0])}</h3>${c.names?.length > 1 ? `<p class="bc-muted">Other name ideas: ${c.names.slice(1).map(esc).join(', ')}</p>` : ''}<p class="bc-muted">${esc((c.handles || []).join(' · '))}</p><p>${esc(c.promise)}</p><p>${esc(c.about)}</p><h4>Repeatable series</h4><ul>${(c.series || []).map(s => `<li>${esc(s)}</li>`).join('')}</ul><dl><dt>Thumbnail / frame</dt><dd>${esc(c.thumbnailStyle)}</dd><dt>Captions</dt><dd>${esc(c.captionPreset)}</dd><dt>Title formula</dt><dd>${esc(c.titleFormula)}</dd></dl><div class="bc-palette">${(c.palette || []).map(p => `<span><i style="background:${/^#[0-9a-f]{6}$/i.test(p) ? p : '#3dbaa8'}"></i>${esc(p)}</span>`).join('')}</div>`;
  function error(el, e) { el.textContent = String(e); el.hidden = false; }
  async function mountConcepts(el, {channelId, direction, onPick}) {
    const locked = String(channelId);
    el.classList.add('bc');
    el.innerHTML = `<header class="bc-heading"><div><h2>Choose a brand direction</h2><p class="bc-muted">Locked channel: ${esc(locked)} · saved draft · publishing off</p></div></header><div class="bc-toolbar"><label>Art source<select data-source><option value="">Automatic (ChatGPT when installed)</option><option value="chatgpt">ChatGPT</option><option value="local">Local FLUX (GPU PC only)</option><option value="template">Clean local template</option><option value="import">Import ChatGPT or other artwork</option></select></label><button data-regen>Generate two concepts</button></div><div data-import hidden class="bc-import"><label>Banner file path (PNG/JPEG, 2560 × 1440)<input data-banner placeholder="Full local file path"></label><label>Avatar file path (PNG/JPEG, square, at least 800 pixels)<input data-avatar placeholder="Full local file path"></label><p class="bc-muted">Use your own original artwork. Official game and streamer marks are not permitted.</p></div><p role="status" data-status></p><p role="alert" data-error hidden></p><div class="bc-grid" data-cards></div>`;
    const select = el.querySelector('[data-source]'), btn = el.querySelector('[data-regen]');
    select.value = direction.artSource || '';
    const toggle = () => { el.querySelector('[data-import]').hidden = select.value !== 'import'; };
    select.onchange = toggle; toggle();
    async function generate() {
      btn.disabled = true; el.querySelector('[data-error]').hidden = true;
      el.querySelector('[data-status]').textContent = 'Preparing two original concepts…';
      try {
        const r = await invoke('brand_concepts', {channelId: locked, direction: {...direction, artSource: select.value, bannerPath: el.querySelector('[data-banner]').value || null, avatarPath: el.querySelector('[data-avatar]').value || null}});
        if (r.channelId !== locked || r.concepts.some(c => c.channelId !== locked)) throw Error('Concept channel mismatch');
        const cards = el.querySelector('[data-cards]');
        cards.innerHTML = r.concepts.map((c, i) => `<article class="bc-card">${banner(c)}<div class="bc-card-body"><div class="bc-identity">${image(c.avatarPreview, 'Avatar preview','bc-avatar')}<p class="bc-muted">Art: ${esc(c.artSource)} · Writer: ${esc(c.writerSource || 'selected writer')}</p></div>${text(c)}${c.reviewFlags?.length ? `<p class="bc-warning">${c.reviewFlags.map(esc).join('<br>')}</p>` : ''}<button data-pick="${i}" ${c.reviewFlags?.length ? 'disabled' : ''}>Review this concept</button></div></article>`).join('');
        cards.querySelectorAll('[data-pick]').forEach(b => { b.onclick = () => {const c = r.concepts[Number(b.dataset.pick)]; onPick?.(c.id, c);}; });
        el.querySelector('[data-status]').textContent = 'Drafts saved. Nothing has been applied to YouTube.';
        btn.textContent = 'Regenerate two concepts';
      } catch (e) { error(el.querySelector('[data-error]'), e); el.querySelector('[data-status]').textContent = ''; }
      finally { btn.disabled = false; }
    }
    btn.onclick = generate;
    // Import needs paths before it can be generated.
    if (select.value !== 'import') await generate();
  }
  async function mountReview(el, {channelId, conceptId, onApplied}) {
    const locked = String(channelId), cid = String(conceptId);
    el.classList.add('bc'); el.innerHTML = '<p role="status">Loading the saved draft and current YouTube branding…</p>';
    try {
      const r = await invoke('brand_review', {channelId: locked, conceptId: cid});
      if (r.channelId !== locked || r.after.channelId !== locked) throw Error('Review channel mismatch');
      const c = r.after, before = r.before;
      el.innerHTML = `<header class="bc-heading"><div><h2>Review channel redesign</h2><p class="bc-muted"><span data-chan-name="${esc(locked)}">${esc(r.channelName)}</span> · ${esc(locked)} · publishing off</p></div></header><div class="bc-grid"><section class="bc-card bc-card-body"><h3>Before</h3>${image(before.bannerPreview, 'Current banner', 'bc-before-banner')}${image(before.avatarPreview, 'Current avatar', 'bc-avatar')}<h4>${esc(before.title)}</h4><p>${esc(before.handle)}</p><p>${esc(before.description)}</p><dl><dt>Keywords</dt><dd>${esc(before.keywords)}</dd><dt>Banner URL</dt><dd class="bc-path">${esc(before.banner || 'Unavailable')}</dd><dt>Avatar URL</dt><dd class="bc-path">${esc(before.avatar || 'Unavailable')}</dd><dt>Local profile</dt><dd>${esc(r.localBefore?.channel_about || 'No saved local profile')}</dd></dl></section><section class="bc-card"><div class="bc-card-body"><h3>After (draft)</h3></div>${banner(c)}<div class="bc-card-body">${image(c.avatarPreview,'Proposed avatar','bc-avatar')}${text(c)}</div></section></div><form class="bc-card bc-card-body" data-form><h3>Approve exact changes</h3><p>Backup is saved before any change. Name, handle and avatar require a separate Studio step. Publishing remains a separate approval.</p><fieldset><legend>Fields to change</legend>${[['local','Local profile and style (publishing off)'],['description','YouTube description'],['keywords','YouTube keywords'],['banner','YouTube banner'],['name','Export name for Studio'],['handle','Export handle for Studio'],['avatar','Export avatar for Studio']].map(([f,label]) => `<label class="bc-check"><input type="checkbox" name="field" value="${f}" checked>${label}</label>`).join('')}</fieldset><label>Type the exact channel ID: <code>${esc(locked)}</code><input data-confirm autocomplete="off" spellcheck="false"></label><p role="alert" data-error hidden></p><button class="primary" data-apply disabled>Apply approved fields</button><p class="bc-muted">Changes apply only to ${esc(r.channelName)} (${esc(locked)}). Existing uploads are untouched.</p></form><div data-result aria-live="polite"></div>`;
      const form = el.querySelector('[data-form]'), confirm = el.querySelector('[data-confirm]'), apply = el.querySelector('[data-apply]');
      const valid = () => { apply.disabled = confirm.value !== locked || !form.querySelector('input[name="field"]:checked') || !!c.reviewFlags?.length; };
      form.oninput = valid;
      form.onsubmit = async e => {
        e.preventDefault(); if (apply.disabled) return;
        apply.disabled = true; el.querySelector('[data-error]').hidden = true;
        try {
          const report = await invoke('brand_apply', {channelId: locked, conceptId: cid, approved: {fields: [...form.querySelectorAll('input[name="field"]:checked')].map(x => x.value), confirmChannelId: confirm.value}});
          showResult(report); onApplied?.(report);
        } catch (e) { error(el.querySelector('[data-error]'), e); valid(); }
      };
      function showResult(report) {
        form.hidden = true;
        const result = el.querySelector('[data-result]');
        result.innerHTML = `<section class="bc-card bc-card-body"><h3>${report.ok ? 'Approved changes processed' : 'Some changes need attention'}</h3><p>${report.publishing ? '<strong>Publishing is on for this channel</strong> (its saved settings publish).' : 'Publishing off.'} Studio steps have not been applied.</p><table><thead><tr><th>Where</th><th>Field</th><th>Result</th><th>Details</th></tr></thead><tbody>${(report.fields || []).map(f => `<tr><td>${esc(f.scope)}</td><td>${esc(f.field)}</td><td>${esc(f.status)}</td><td>${esc(f.detail)}</td></tr>`).join('')}</tbody></table><p class="bc-path">Export folder: ${esc(report.exportDir || 'See backup folder')}</p><p class="bc-muted">Studio: set the approved name and handle under Profile, then upload the exported avatar. Restore old values and images from the backup when rolling back.</p><div class="bc-toolbar"><button data-studio>Open YouTube Studio</button><button data-rollback>Rollback saved branding</button></div><p data-rollback-error role="alert" hidden></p></section>`;
        result.querySelector('[data-studio]').onclick = () => invoke('open_link', {url: report.studioUrl}).catch(e => error(result.querySelector('[data-rollback-error]'),e));
        result.querySelector('[data-rollback]').onclick = async e => {
          e.target.disabled = true;
          try { showResult(await invoke('brand_rollback', {channelId: locked, backupId: report.backupId})); }
          catch (err) { error(result.querySelector('[data-rollback-error]'),err); e.target.disabled = false; }
        };
      }
    } catch (e) { el.innerHTML = '<p role="alert"></p>'; el.firstChild.textContent = String(e); }
  }
  window.BrandConvert = {mountConcepts, mountReview};
})();
