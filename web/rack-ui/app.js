// Rack UI (docs/ui/RADIO_CODEC_UI.md draft 2) on the rack's control API (docs/control/API.md):
// the state document, its WebSocket (changes, results, meters), the staged air settings (/air)
// and the air actions. No framework, no build step. What the rack offers comes from /features.
'use strict';

// ---------------------------------------------------------------- helpers
const $ = (s, r = document) => r.querySelector(s);
function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'html') el.innerHTML = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'style') el.style.cssText = v;
    else if (k in el && typeof v !== 'string') el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of kids.flat()) if (c != null && c !== false) el.append(c.nodeType ? c : String(c));
  return el;
}
const P = 'viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6"><';
const SVG = {
  lock: `<svg ${P}rect x="3" y="7" width="10" height="7" rx="1.5"/><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2"/></svg>`,
  unlock: `<svg ${P}rect x="3" y="7" width="10" height="7" rx="1.5"/><path d="M5.5 7V5a2.5 2.5 0 0 1 4.9-.7"/></svg>`,
  phones: `<svg ${P}path d="M2.5 10V8a5.5 5.5 0 0 1 11 0v2"/><rect x="2" y="9.5" width="3" height="4.5" rx="1"/><rect x="11" y="9.5" width="3" height="4.5" rx="1"/></svg>`,
  link: `<svg ${P}path d="M6.5 9.5l3-3M7 4.5l1-1a2.8 2.8 0 0 1 4 4l-1 1M9 11.5l-1 1a2.8 2.8 0 0 1-4-4l1-1"/></svg>`,
  unlink: `<svg ${P}path d="M7 4.5l1-1a2.8 2.8 0 0 1 4 4l-1 1M9 11.5l-1 1a2.8 2.8 0 0 1-4-4l1-1M3 3l2 2M13 13l-2-2"/></svg>`,
};
let toastT = 0;
function toast(msg, info) {
  const t = $('#toast');
  t.textContent = msg;
  t.className = 'show' + (info ? ' info' : '');
  clearTimeout(toastT);
  toastT = setTimeout(() => (t.className = ''), info ? 2500 : 5000);
}
const pref = {
  get(k, d) { try { const v = localStorage.getItem('rackui.' + k); return v == null ? d : JSON.parse(v); } catch { return d; } },
  set(k, v) { try { localStorage.setItem('rackui.' + k, JSON.stringify(v)); } catch { /* private window */ } },
};
const fmtDb = (v) => (v <= -90 ? '-inf' : (v > 0 ? '+' : '') + Number(v).toFixed(1));
const mhz = (k) => (k / 1000).toFixed(3);
const NAME_RE = /^[A-Za-z0-9 -]{1,8}$/;
const WN = { stereo: 'St', mono: 'Mo' };
const FLOOR = 470000;

// ---------------------------------------------------------------- the API
let S = null; // the state document (GET /api/v1/state), kept current by `changed`
const LM = {}, CP = {}; // per carrier: /api/v1/link_modes, /api/v1/chanplan
let ws = null, nextId = 1, waiting = {};
const IN = {}; // input id -> peak dBFS, from the meter stream
let D = null; // the view model, derived from S (build)
let tab = (location.hash || '#mixes').slice(1);
let advanced = pref.get('advanced', false);
// The API password (C10): with one set the whole API needs it. The rack keeps this browser
// logged in with a session cookie (POST /api/v1/login; HttpOnly, sent with every request and the
// WebSocket's upgrade); the page never keeps the password. A 401 goes back to the login.
const get = async (p) => { const r = await fetch('/api/v1/' + p, { signal: AbortSignal.timeout(5000) }); if (r.status === 401) login(); if (!r.ok) throw new Error(p); return r.json(); };
// a REST write; resolves with [status, body]
async function rest(method, p, body) {
  const r = await fetch('/api/v1/' + p, { method, headers: { 'Content-Type': 'application/json' }, body: body == null ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(8000) });
  const j = await r.json().catch(() => ({}));
  if (r.status === 401 && p !== 'login' && p !== 'config/auth') login((j.error || {}).message);
  return [r.status, j];
}
// the login page, before anything else (no connection meanwhile)
let locked = false;
function login(msg) {
  if (locked) return;
  locked = true;
  clearTimeout(retryT);
  const w = ws;
  ws = null;
  if (w) { w.onclose = null; try { w.close(); } catch { /* closed */ } }
  let v = '';
  const err = h('p', { class: 'muted' }, msg && !/needs its password/.test(msg) ? msg : '');
  const go = async (e) => {
    e.preventDefault();
    try {
      const [code, j] = await rest('POST', 'login', { password: v });
      if (code === 200) return location.reload();
      err.textContent = (j.error || {}).message || 'refused';
    } catch { err.textContent = 'No answer from the rack'; }
  };
  closeDlg();
  $('#main').replaceChildren(h('form', { class: 'card', onsubmit: go }, h('h3', {}, 'Password'),
    h('p', {}, 'This rack needs its password.'),
    h('input', { type: 'password', autocomplete: 'current-password', oninput: (e) => (v = e.target.value) }), err,
    h('div', { class: 'acts' }, h('button', { class: 'btn primary', type: 'submit' }, 'Log in'))));
  setTimeout(() => { const i = $('#main input'); if (i) i.focus(); }, 0);
}

// the state without the send matrices (routes stand for them here), then each radio's link
// modes and channel plan, all at once; every load reads them again (a reflashed rack may
// report other modes, latencies or plans)
async function load() {
  const st = await get('state?sends=0');
  const radios = st.carriers.filter((c) => c.radio).map((c) => c.id);
  await Promise.all(radios.flatMap((c) => [
    get('link_modes?carrier=' + c).then((x) => (LM[c] = x)),
    get('chanplan?carrier=' + c).then((x) => (CP[c] = x), () => (CP[c] = CP[c] || null)),
  ]));
  S = st;
  render(true);
}
// The connection: the WebSocket carries changes and meters (10 a second). A rack that reboots
// or is reflashed may never close the socket, so silence counts as a drop too. After a drop the
// page shows "reconnecting", retries from 0.5 s doubling to 5 s, and reloads the whole state.
const RETRY_MIN_MS = 500, RETRY_MAX_MS = 5000, SILENT_MS = 3000;
let retryMs = RETRY_MIN_MS, retryT = 0, lastMsg = 0, everConnected = false;
function setConn(state) {
  $('#conn').className = 'dot' + (state === 'on' ? ' on' : state === 'retry' ? ' retry' : '');
  $('#conn').title = state === 'on' ? 'connected' : 'reconnecting';
  document.body.classList.toggle('offline', state !== 'on' && everConnected);
  const b = $('#offline');
  if (b) b.hidden = !(state !== 'on' && everConnected);
}
function lost() {
  const w = ws;
  ws = null;
  if (w) { w.onopen = w.onclose = w.onmessage = w.onerror = null; try { w.close(); } catch { /* already closed */ } }
  for (const k in waiting) waiting[k][1]({ message: 'connection lost' });
  waiting = {};
  setConn('retry');
  clearTimeout(retryT);
  retryT = setTimeout(connect, retryMs);
  retryMs = Math.min(retryMs * 2, RETRY_MAX_MS);
}
async function loadRetry(w) {
  for (let ms = RETRY_MIN_MS; ws === w; ms = Math.min(ms * 2, RETRY_MAX_MS)) {
    try { await load(); return; } catch { await new Promise((r) => setTimeout(r, ms)); }
  }
}
// An attempt still connecting after SILENT_MS is a drop as well: with the cable out it would wait
// on the OS's TCP timeout (a minute or more), past the rack coming back.
setInterval(() => { if (ws && ws.readyState <= 1 && performance.now() - lastMsg > SILENT_MS) lost(); }, 1000);
function connect() {
  if (locked) return;
  lastMsg = performance.now();
  const w = (ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/api/v1/ws'));
  w.binaryType = 'arraybuffer';
  w.onopen = () => {
    lastMsg = performance.now();
    retryMs = RETRY_MIN_MS;
    everConnected = true;
    setConn('on');
    send({ op: 'meters', rate_hz: 10, format: 'binary' });
    loadRetry(w);
  };
  w.onclose = lost;
  w.onmessage = (e) => {
    lastMsg = performance.now();
    if (typeof e.data !== 'string') return meters(new Uint8Array(e.data));
    const m = JSON.parse(e.data);
    if (m.op === 'result' && !m.ok && (m.error || {}).code === 'unauthorized') return login(m.error.message);
    if (m.op === 'result' && waiting[m.id]) {
      const [ok, bad] = waiting[m.id];
      delete waiting[m.id];
      m.ok ? ok(m) : bad(m.error || {});
    } else if (m.op === 'changed' && S) {
      let lost = !!m.reload;
      for (const [p, v] of Object.entries(m.changes)) lost = !setPath(p, v) || lost;
      S.rev = m.rev;
      if (lost) load().catch(() => {});
      else render();
      if (Object.keys(m.changes).some((p) => /^\/carriers\/\d+\/(freq_khz|channel)/.test(p))) refreshPlans();
    } else if (m.op === 'topology') load().catch(() => {});
  };
}
function send(m) { if (ws && ws.readyState === 1) ws.send(JSON.stringify(m)); }
// one request; resolves with its result, rejects (with a toast) with the refusal
function call(m) {
  return new Promise((ok, bad) => {
    if (!ws || ws.readyState !== 1) { toast('Not connected to the rack'); return bad({}); }
    m.id = nextId++;
    waiting[m.id] = [ok, (e) => { toast(e.message || 'refused'); bad(e); }];
    ws.send(JSON.stringify(m));
  });
}
const patch = (changes) => call({ op: 'patch', changes });
const action = (name, args, confirm) => call({ op: 'action', name, args: args || {}, confirm: !!confirm });
// a changed leaf into S; false when the path is not in it (the client then reloads)
function setPath(path, v) {
  const seg = path.split('/').slice(1);
  let o = S;
  for (let i = 0; i < seg.length; i++) {
    const k = seg[i];
    if (o == null || typeof o !== 'object') return false;
    // the send matrices are not read here (`?sends=0`): their changes need nothing
    if (k === 'sends' && !(k in o)) return true;
    if (i === seg.length - 1) {
      if (Array.isArray(o) || !(k in o)) return false;
      o[k] = v;
      return true;
    }
    o = Array.isArray(o) ? (o.find((e) => e && typeof e === 'object' && 'id' in e && String(e.id) === k) ?? o[+k]) : o[k];
  }
  return false;
}
let planT = 0;
function refreshPlans() {
  clearTimeout(planT);
  planT = setTimeout(async () => { for (const c in CP) CP[c] = await get('chanplan?carrier=' + c).catch(() => CP[c]); render(); }, 300);
}

// ---------------------------------------------------------------- the view model
const NOTE = { same_channel: 'same channel as Radio ', incompatible: 'too close to Radio ', unchecked: 'not checked against Radio ', other_table: 'other plan than Radio ' };
const noteText = (ns) => ns.filter((n) => NOTE[n.code]).map((n) => NOTE[n.code] + (n.carrier + 1)).join(', ');
const staged = (c) => (S.air.dirty ? S.air.carriers[c] : S.carriers[c]);
const lay = (l) => l.map((w) => (w === 'stereo' ? 'S' : 'M')).join('');
const slotsOf = (l) => [...l].reduce((n, x) => n + (x === 'S' ? 2 : 1), 0);
const modeOf = (c, name) => LM[c] && LM[c].modes.find((m) => m.name === name);
const fits = (c, car) => { const m = modeOf(c, car.link_mode); return !!m && m.layouts.includes(lay(car.layout)); };
const label = (c, name) => { const m = modeOf(c, name); return m ? m.label : name; };
const label0 = label;
const radios = () => S.carriers.filter((c) => c.radio).map((c) => c.id);
const ids = () => S.inputs.map((i) => i.id);
const inName = (id) => (S.inputs.find((i) => i.id === id) || { name: 'input ' + id }).name;
const partner = (id) => (id % 2 === 0 && ids().includes(id + 1) ? id + 1 : id % 2 && ids().includes(id - 1) ? id - 1 : null);
const pairLinked = (id) => { const f = id - (id % 2), i = S.inputs.find((x) => x.id === f); return !!(i && i.stereo && partner(f) === f + 1); };
const slotName = (id) => { const sl = S.slots[Math.floor(id / S.limits.inputs_per_slot)]; return `Slot ${sl.label}` + (sl.module ? ` (${sl.module.name})` : ''); };
// a mode's latency: the rack's measured end-to-end figure when it has one, else its model
const latText = (m) => (m.measured_us != null ? `${(m.measured_us / 1000).toFixed(1)} ms` : `${(m.latency_us / 1000).toFixed(1)} ms model`);
const latTitle = (m) => (m.measured_us != null ? `measured end to end: ${m.measured}` : 'design model, not measured on this rack');
function modeFacts(m, wkhz) {
  const most = (f) => Math.max(0, ...m.layouts.filter(f).map((l) => l.length));
  const st = most((l) => !l.includes('M')), mo = most((l) => !l.includes('S')), slots = Math.max(0, ...m.layouts.map(slotsOf));
  return { mixes: `${st} stereo or ${mo} mono`, st, slots, wmas: slots / (wkhz / 1000) >= 3 };
}
function locate(id) {
  for (const c of radios()) {
    const car = staged(c);
    let p = car.mixes.indexOf(id);
    if (p >= 0) return { c, p, width: car.layout[p], parked: false };
    p = car.inactive_mixes.indexOf(id);
    if (p >= 0) return { c, p, width: car.inactive_layout[p], parked: true };
  }
  return null;
}
function freeId() {
  const used = new Set();
  for (const c of S.carriers) { const s = staged(c.id); s.mixes.forEach((x) => used.add(x)); s.inactive_mixes.forEach((x) => used.add(x)); }
  for (let id = 0; id < S.limits.mixes; id++) if (!used.has(id)) return id;
  return null;
}

function build() {
  const F = S.features, rs = radios(), mixes = {}, parked = [];
  const R = rs.map((c) => {
    const car = staged(c), app = S.carriers[c], w = app.bandwidth_khz, m = modeOf(c, car.link_mode), l = lay(car.layout), ok = fits(c, car);
    const cp = CP[c], lo = car.freq_khz - w / 2;
    const add = (x) => (!m ? 'unknown mode' : !m.layouts.includes(l + x) ? 'does not fit this radio in this mode' : freeId() == null ? 'every mix definition is in use' : null);
    const groups = !cp ? [] : cp.groups.map((g) => ({
      name: g.name, n: g.channels.length, span: g.channels.length ? `${mhz(g.channels[0].khz)}-${mhz(g.channels[g.channels.length - 1].khz)}` : '',
      channels: g.channels.map((x, k) => ({ ch: k + 1, khz: x.khz, mhz: mhz(x.khz), red: noteText(x.notes), current: x.khz === app.freq_khz, edge: x.khz - w / 2 < FLOOR ? 'under 470' : '' })),
    }));
    return {
      radio: c, card: app.radio.type === 'si4463' ? 'Si4463' : 'FG23', enabled: car.rf_on, enabled_applied: app.rf_on, on_air: app.state === 'on_air',
      // RF OFF: its own switch (applied) or the system switch off
      rf_off: F.rf_switch && (!app.rf_on || S.system.rf_on === false),
      freq_khz: car.freq_khz, freq_applied_khz: app.freq_khz, freq_mhz: mhz(car.freq_khz), group_ch: car.channel_label,
      freq_ui: { groups, group: car.group, table: cp && cp.profile, min_khz: FLOOR + w / 2, width_khz: w },
      edges: `${mhz(lo)}-${mhz(lo + w)}`, edge_ok: lo >= FLOOR, power_mw: app.tx_power_mw,
      warnings: app.warnings.filter((n) => NOTE[n.code]).map((n) => NOTE[n.code] + (n.carrier + 1)),
      slots: slotsOf(l), max_slots: m ? modeFacts(m, w).slots : 0, fits: ok,
      overflow: ok ? null : car.layout.length ? 'These mixes do not fit this radio in this mode' : 'A radio carries at least one mix',
      above_advertised: [...l].filter((x) => x === 'S').length > 2, density: (slotsOf(l) / (w / 1000)).toFixed(1),
      mixes: car.mixes.filter((x) => x != null), add_mono: add('M'), add_stereo: add('S'),
    };
  });
  for (const c of rs) parked.push(...staged(c).inactive_mixes);
  for (const r of R) for (const id of r.mixes) mixes[id] = mixView(id);
  for (const id of parked) mixes[id] = mixView(id);
  // the Apply summary: staged against applied
  const changes = [], lines = [], blocking = [];
  const a0 = rs.length ? S.carriers[rs[0]] : null, s0 = rs.length ? staged(rs[0]) : null;
  if (a0 && s0.link_mode !== a0.link_mode) changes.push(`Mode: ${label(rs[0], a0.link_mode)} → ${label(rs[0], s0.link_mode)}`);
  for (const r of R) {
    const a = S.carriers[r.radio], s = staged(r.radio), n = `Radio ${r.radio + 1}`, mx = (c) => c.mixes.map((id, k) => `${id}${c.layout[k]}`).join();
    if (s.freq_khz !== a.freq_khz || s.channel_label !== a.channel_label) changes.push(`${n} ${mhz(a.freq_khz)} → ${mhz(s.freq_khz)}${s.channel_label ? ' (' + s.channel_label + ')' : ''}`);
    if (s.rf_on !== a.rf_on) changes.push(`${n} ${s.rf_on ? 'on' : 'off'}`);
    if (mx(s) !== mx(a)) changes.push(`${n} mixes: ${s.mixes.map((id, k) => `${S.mixes[id].name} ${WN[s.layout[k]]}`).join(', ') || 'none'}`);
    if (s.inactive_mixes.join() !== a.inactive_mixes.join()) changes.push(`Deactivated: ${s.inactive_mixes.map((id) => S.mixes[id].name).join(', ') || 'none'}`);
    lines.push({ k: n, v: `${mhz(s.freq_khz)} MHz · ${label(r.radio, s.link_mode)} · ${s.mixes.length} mixes, ${r.slots} of ${r.max_slots} slots` });
    if (!r.fits) blocking.push(`${n}: ${r.overflow}`);
    if (!r.edge_ok) blocking.push(`${n}: low edge under 470.000 MHz`);
  }
  const options = { mono: [], stereo: [] };
  for (const i of S.inputs) {
    options.mono.push({ value: String(i.id), label: i.name, group: slotName(i.id) });
    if (i.id % 2 === 0 && partner(i.id) === i.id + 1) options.stereo.push({ value: 'dpair:' + i.id, label: `${i.name}/${inName(i.id + 1)}`, group: slotName(i.id) });
  }
  for (const i of S.inputs) options.stereo.push({ value: String(i.id), label: i.name + ' (both)', group: slotName(i.id) });
  const wk = a0 ? a0.bandwidth_khz : 1300;
  const modes = a0 && LM[rs[0]] ? LM[rs[0]].modes.map((m) => {
    const f = modeFacts(m, wk);
    return { key: m.name, label: m.label, latency: latText(m), latency_title: latTitle(m), mixes_per_radio: f.mixes, width_mhz: wk / 1000, wmas: f.wmas, above_advertised: f.st > 2,
      enabled: !!m.layouts.length, now: R.map((r) => `R${r.radio + 1} ${m.layouts.includes(lay(staged(r.radio).layout)) ? 'fits' : 'does not fit'}`).join(', ') };
  }) : [];
  const tot = R.reduce((t, r) => ((t.slots += r.slots), (t.on += r.mixes.length), t), { slots: 0, on: 0 });
  D = {
    F, lock: S.air.lock, undo: S.air.undo, radios: R, parked, mixes, modes, options,
    mode: { staged: s0 && { key: s0.link_mode, label: label(rs[0], s0.link_mode) }, applied: a0 && { key: a0.link_mode } },
    summary: { changes: S.air.dirty || S.air.preset != null ? (S.air.preset != null ? [...changes, 'names, inputs and levels of the preset'] : changes) : [], lines, warnings: R.flatMap((r) => r.warnings.map((w) => `Radio ${r.radio + 1}: ${w}`)), blocking, can_apply: !blocking.length && (S.air.dirty || S.air.preset != null) },
    totals: `On air ${tot.on} mixes, ${tot.slots} slots · ${parked.length} deactivated · ` + R.map((r) => `R${r.radio + 1} ${r.slots}/${r.max_slots}`).join(' · '),
    region: a0 ? a0.region : '',
    preset: S.air.preset != null ? ((S.presets.find((p) => p.id === S.air.preset) || {}).name || 'preset') : null,
  };
}
function mixView(id) {
  const x = S.mixes[id], at = locate(id), st = !at || at.width === 'stereo', r = x.route, routes = [];
  let value = 'matrix', text = 'matrix (sends)';
  if (r) {
    const [a, b] = r;
    if (a != null) routes.push({ input: a, side: st ? 'L' : 'M' });
    if (b != null && (st || b !== a)) routes.push({ input: b, side: st ? 'R' : 'M' });
    if (a == null && b == null) [value, text] = ['none', 'None'];
    else if (a === b) [value, text] = [String(a), inName(a) + (st ? ' (both)' : '')];
    else if (st && partner(a) === b && a < b) [value, text] = ['dpair:' + a, `${inName(a)}/${inName(b)}`];
    else if (st) [value, text] = [`split:${a}|${b}`, `L ${inName(a)} / R ${inName(b)}`];
    else [value, text] = [`pair:${a}|${b}`, `${inName(a)} + ${inName(b)} (summed)`];
  }
  return { id, name: x.name, width: st ? 'St' : 'Mo', level_db: x.master.gain_db, mute: x.master.mute, linked: x.linked, route: r, routes,
    input_value: value, input_text: text, where: at ? (at.parked ? 'off' : `R${at.c + 1}`) : 'off', on_air: x.carrier != null };
}

// ---------------------------------------------------------------- operations
// Air settings (mode, mixes on radios, width, Deactivated, frequency, on/off) are staged under
// /air and go on air with `apply`; names, routes, levels and mutes are live.
function lists() {
  const o = {};
  for (const c of radios()) { const s = staged(c); o[c] = { mixes: [...s.mixes], layout: [...s.layout], im: [...s.inactive_mixes], il: [...s.inactive_layout] }; }
  return o;
}
function stage(o) { return patch(stageChanges(o)); }
function stageChanges(o) {
  const ch = {};
  for (const [c, l] of Object.entries(o)) {
    const p = `/air/carriers/${c}/`;
    Object.assign(ch, { [p + 'layout']: l.layout, [p + 'mixes']: l.mixes, [p + 'inactive_layout']: l.il, [p + 'inactive_mixes']: l.im });
  }
  return ch;
}
// The radios' mixes for link mode `mode`: each radio whose mixes do not fit it gives up its
// last ones to Deactivated (in their order) until they fit. { o, off: [mix ids], bad: [radios
// that do not fit even with one mix] }
function fitTo(mode) {
  const o = lists(), off = [], bad = [];
  for (const c of radios()) {
    const l = o[c], gone = [];
    while (l.mixes.length > 1 && !fits(c, { link_mode: mode, layout: l.layout })) { gone.unshift([l.mixes.pop(), l.layout.pop()]); }
    if (l.mixes.length && !fits(c, { link_mode: mode, layout: l.layout })) bad.push(c);
    for (const [id, w] of gone) { l.im.push(id); l.il.push(w); off.push(id); }
  }
  return { o, off, bad };
}
function take(o, id) {
  for (const l of Object.values(o)) {
    for (const [ids, ws] of [[l.mixes, l.layout], [l.im, l.il]]) {
      const p = ids.indexOf(id);
      if (p >= 0) { ids.splice(p, 1); return ws.splice(p, 1)[0]; }
    }
  }
  return 'stereo';
}
function put(o, id, w, to, index) {
  const l = o[to === 'parked' ? radios()[0] : to], [ids, ws] = to === 'parked' ? [l.im, l.il] : [l.mixes, l.layout];
  const i = Math.max(0, Math.min(index ?? ids.length, ids.length));
  ids.splice(i, 0, id);
  ws.splice(i, 0, w);
}
const wid = (w) => (w === 'St' ? 'stereo' : 'mono');
const OPS = {
  set_mode: ({ mode }) => patch(Object.fromEntries(radios().map((c) => [`/air/carriers/${c}/link_mode`, mode]))),
  // the mode and the mixes that fit it, staged together (the rack refuses a mode the staged
  // mixes do not fit)
  set_mode_fit: ({ mode, o }) => patch({ ...Object.fromEntries(radios().map((c) => [`/air/carriers/${c}/link_mode`, mode])), ...stageChanges(o) }),
  radio_enabled: ({ radio, on }) => patch({ [`/air/carriers/${radio}/rf_on`]: on }),
  set_power: ({ radio, mw }) => patch({ [`/carriers/${radio}/tx_power_mw`]: mw }),
  set_freq: ({ radio, khz, group }) => {
    const g = group && CP[radio] && CP[radio].groups.find((x) => x.name === group), k = g ? g.channels.findIndex((x) => x.khz === khz) : -1;
    const p = `/air/carriers/${radio}/`;
    return patch(k >= 0 ? { [p + 'group']: group, [p + 'channel']: k } : { [p + 'freq_khz']: khz });
  },
  add_mix: ({ to, width }) => { const o = lists(); put(o, freeId(), wid(width), to == null ? 'parked' : to); return stage(o); },
  move_mix: ({ mix, to, index }) => { const o = lists(), w = take(o, mix); put(o, mix, w, to, index); return stage(o); },
  delete_mix: ({ mix }) => { const o = lists(); take(o, mix); return stage(o); },
  set_width: ({ mix, width }) => { const o = lists(), at = locate(mix), l = o[at.c]; (at.parked ? l.il : l.layout)[at.p] = wid(width); return stage(o); },
  overflow_to_parked: ({ radio }) => {
    const o = lists(), l = o[radio], mode = staged(radio).link_mode;
    while (l.mixes.length > 1 && !fits(radio, { link_mode: mode, layout: l.layout })) { l.im.push(l.mixes.pop()); l.il.push(l.layout.pop()); }
    return stage(o);
  },
  set_name: ({ mix, name }) => patch({ [`/mixes/${mix}/name`]: name }),
  set_level: ({ mix, db }) => patch({ [`/mixes/${mix}/master/gain_db`]: db }),
  set_mute: ({ mix, on }) => patch({ [`/mixes/${mix}/master/mute`]: on }),
  set_input: ({ mix, input }) => {
    let r = [null, null];
    if (input.startsWith('dpair:')) { const a = +input.slice(6); r = [a, a + 1]; }
    else if (input.includes('|')) r = input.split(':')[1].split('|').map(Number);
    else if (input !== 'none') r = [+input, +input];
    return patch({ [`/mixes/${mix}/route`]: r });
  },
  // a click in the matrix: a mono column takes one input; a linked stereo mix takes a linked
  // pair the right way round; otherwise each side its own (a route with one side empty plays
  // its input on both, so clearing one of two equal sides clears both)
  matrix_route: ({ mix, input, side, on }) => {
    const m = D.mixes[mix];
    let [a, b] = m.route || [null, null];
    if (side === 'M') [a, b] = on ? [input, input] : [null, null];
    else if (m.linked && pairLinked(input)) { const f = input - (input % 2); [a, b] = on ? [f, f + 1] : [null, null]; }
    else if (side === 'L') { if (!on && b === a) b = null; a = on ? input : null; }
    else { if (!on && a === b) a = null; b = on ? input : null; }
    return patch({ [`/mixes/${mix}/route`]: [a, b] });
  },
  matrix_link: ({ mix, on }) => patch({ [`/mixes/${mix}/linked`]: on }),
  input_link: ({ row, on }) => patch({ [`/inputs/${row}/stereo`]: on }),
  lock: ({ on }) => patch({ '/air/lock': on }),
  apply: ({ follow }) => action('apply', { follow }, true),
  discard: () => action('discard'),
  undo: () => action('undo'),
  pair: ({ radio }) => action('pair', { carrier: radio }),
};
const op = (name, args) => OPS[name](args || {});
const tryOp = (name, args) => op(name, args).catch(() => render(true));
// Picking a mode: one the staged mixes do not fit offers the fitting layout (the last mixes to
// Deactivated) for confirmation; staged, it shows in the changes bar until Apply or Discard.
function pickMode(key) {
  if (radios().every((c) => fits(c, { link_mode: key, layout: staged(c).layout }))) return tryOp('set_mode', { mode: key });
  const f = fitTo(key), name = label(radios()[0], key);
  if (f.bad.length) { toast(`${name} carries none of these mixes on Radio ${f.bad.map((c) => c + 1).join(', ')}`); return render(true); }
  const names = f.off.map((id) => S.mixes[id].name).join(', ');
  openDlg(h('div', { class: 'box2' }, h('h2', {}, `${name}: these mixes do not fit`),
    h('p', {}, `${name} does not carry the mixes as they are. To fit, deactivate: `, h('b', {}, names), '.'),
    h('p', { class: 'muted small' }, 'Staged with the mode: shown in the changes bar, nothing goes on air until you apply. Discard brings them back.'),
    acts(['Cancel', () => { closeDlg(); render(true); }], [`Deactivate ${f.off.length} and stage ${name}`, () => { closeDlg(); tryOp('set_mode_fit', { mode: key, o: f.o }); }, 'primary'])));
}

// Re-rendering replaces the controls, so a change never re-renders under the operator's hand:
// not while a slider is held, a text field has focus, or (for changes) a dropdown has focus.
let holding = false, pendingRender = false;
document.addEventListener('pointerdown', (e) => { if (e.target.closest && e.target.closest('#main input[type=range]')) holding = true; }, true);
for (const ev of ['pointerup', 'pointercancel']) {
  addEventListener(ev, () => { if (holding) { holding = false; if (pendingRender) setTimeout(() => render(), 0); } }, true);
}
function render(force) {
  if (!S || locked) return;
  const a = document.activeElement, inMain = a && $('#main').contains(a);
  if (holding || (inMain && a.tagName === 'INPUT' && (a.type === 'text' || a.type === 'password')) || (!force && inMain && a.tagName === 'SELECT')) {
    pendingRender = true;
    return;
  }
  pendingRender = false;
  build();
  if (tab === 'scan' && !D.F.scan) tab = 'mixes';
  for (const n of document.querySelectorAll('#nav a')) {
    n.classList.toggle('on', n.dataset.tab === tab);
    if (n.dataset.tab === 'scan') n.hidden = !D.F.scan;
  }
  // the system RF switch: the header's button, and the banner while it is off
  const rfOn = S.system.rf_on !== false, rb = $('#rfsys');
  rb.hidden = !D.F.rf_switch;
  rb.className = 'btn rfbtn' + (rfOn ? '' : ' off');
  rb.textContent = rfOn ? 'RF on' : 'RF OFF';
  rb.disabled = D.lock;
  rb.title = D.lock ? 'Unlock to switch RF for all radios' : rfOn ? 'System RF switch: on. Click to turn every radio off' : 'System RF switch: off, no radio transmits. Click to turn back on';
  $('#rfoff').hidden = !D.F.rf_switch || rfOn;
  // held under the sticky header
  $('#rfoff').style.top = $('#top').offsetHeight + 'px';
  const lk = $('#lock');
  lk.className = 'btn lockbtn' + (D.lock ? ' locked' : '');
  lk.innerHTML = (D.lock ? SVG.lock : SVG.unlock) + (D.lock ? 'Locked' : 'Unlocked');
  $('#undo').disabled = !D.undo || D.lock;
  $('#undo').title = D.lock ? 'Unlock to undo the last Apply' : 'Undo the last Apply (itself an Apply, with its own summary)';
  // keep the page's and the matrix's scroll positions across the re-render
  const sy = scrollY, mx = $('.mxwrap'), mxs = mx ? [mx.scrollTop, mx.scrollLeft] : null, main = $('#main');
  main.style.minHeight = main.offsetHeight + 'px';
  main.replaceChildren(tab === 'matrix' ? viewMatrix() : tab === 'scan' ? viewScan() : tab === 'system' ? viewSystem() : tab === 'firmware' ? viewFirmware() : viewMixes());
  const mx2 = $('.mxwrap');
  if (mx2 && mxs) [mx2.scrollTop, mx2.scrollLeft] = mxs;
  scrollTo(scrollX, sy);
  main.style.minHeight = '';
  renderBar();
}
document.addEventListener('focusout', () => { if (pendingRender) setTimeout(() => render(), 0); });
// after its own handlers (bubbling): a picked dropdown lets go of the focus, so the change it
// staged (and every later one) re-renders at once instead of at the next click elsewhere
document.addEventListener('change', (e) => { if (e.target.tagName === 'SELECT' && $('#main').contains(e.target)) e.target.blur(); });

// ---------------------------------------------------------------- the changes bar (spec §4.1)
function renderBar() {
  const bar = $('#bar'), ch = D.summary.changes;
  bar.hidden = !ch.length || D.lock;
  if (bar.hidden) return;
  bar.replaceChildren(
    h('span', { class: 'txt' }, h('b', {}, `${ch.length} change${ch.length > 1 ? 's' : ''} not applied: `), ch.join('; ')),
    h('button', { class: 'btn', onclick: () => tryOp('discard') }, 'Discard'),
    h('button', { class: 'btn primary', onclick: reviewDialog }, 'Review and apply'));
}

// ---------------------------------------------------------------- Mixes tab
const facts = (m) => `${m.mixes_per_radio} per radio · ${m.latency} · ${m.width_mhz} MHz`;
const badges = (m) => [
  m.wmas ? h('span', { class: 'badge wmas', title: 'reaches 3 audio channels per MHz' }, '≥3 ch/MHz') : null,
  m.above_advertised ? h('span', { class: 'badge adv', title: 'The product promise is 2 stereo mixes per radio' }, 'above advertised') : null,
  !m.enabled ? h('span', { class: 'badge off' }, 'no layout on this radio') : null,
];
function viewModeBar() {
  const cur = D.mode.staged, locked = D.lock;
  if (!cur) return h('div', { class: 'modebar muted' }, 'No radio detected.');
  const m0 = D.modes.find((m) => m.key === cur.key);
  let picker;
  if (!advanced) {
    const list = h('div', { class: 'modelist', hidden: true });
    const btn = h('button', { class: 'btn modebtn', disabled: locked, onclick: (e) => { e.stopPropagation(); list.hidden = !list.hidden; } },
      h('span', {}, h('span', { class: 'cur' }, cur.label), cur.key !== D.mode.applied.key ? h('span', { class: 'staged', style: 'margin-left:8px' }, 'staged') : null),
      h('span', { class: 'chev' }, '▾'));
    // every mode the rack lists, always in its fixed order (rules 1.11, 8.3)
    for (const m of D.modes) {
      list.append(h('button', { class: 'modeitem' + (m.key === cur.key ? ' cur' : '') + (m.enabled ? '' : ' dis'), disabled: !m.enabled, onclick: () => { list.hidden = true; pickMode(m.key); } },
        h('div', { class: 'row wrap' }, h('span', { class: 't' }, m.label), ...badges(m)),
        h('div', { class: 'facts', title: m.latency_title }, facts(m)),
        m.above_advertised ? h('div', { class: 'note' }, 'Above the advertised 2 stereo mixes per radio') : null,
        h('div', { class: 'now' }, 'now: ' + m.now)));
    }
    picker = h('div', { class: 'modepick' }, btn, list);
  } else {
    // the advanced view: the radio card's modulation (one per card) and each mode's codec
    const R = D.radios[0];
    picker = h('div', { class: 'row wrap' }, h('span', { class: 'muted' }, 'Modulation'),
      h('select', { disabled: true }, h('option', {}, `${LM[R.radio].radio_profile} · ${R.freq_ui.width_khz / 1000} MHz`)),
      h('span', { class: 'muted' }, 'Codec'),
      h('select', { disabled: locked, onchange: (e) => pickMode(e.target.value) },
        D.modes.map((m) => h('option', { value: m.key, selected: m.key === cur.key, disabled: !m.enabled }, `${m.label} · ${m.latency} · ${m.mixes_per_radio}`))));
  }
  const seg = (on, t) => h('button', { class: advanced === on ? 'on' : '', onclick: () => { advanced = on; pref.set('advanced', on); render(); } }, t);
  return h('div', { class: 'modebar' },
    h('div', { class: 'row wrap' }, h('span', { class: 'muted' }, 'Mode'), picker, h('span', { class: 'seg' }, seg(false, 'Simple'), seg(true, 'Advanced')), h('span', { class: 'sp' }),
      D.F.presets ? h('button', { class: 'btn', onclick: presetsDialog }, 'Presets') : null),
    m0 ? h('div', { class: 'row wrap', style: 'margin-top:8px' }, h('span', { class: 'muted small', title: m0.latency_title }, facts(m0)), ...badges(m0)) : null,
    m0 && m0.above_advertised ? h('div', { class: 'note', style: 'margin-top:4px' }, 'This mode carries more than the advertised 2 stereo mixes per radio.') : null,
    D.preset ? h('div', { class: 'note', style: 'margin-top:4px' }, `Preset "${D.preset}" recalled: review and apply.`) : null);
}
function viewMixes() {
  return h('div', {}, viewModeBar(), h('div', { class: 'boxes' }, D.radios.map(viewRadio)), viewParked(), h('div', { class: 'totals' }, D.totals));
}
function viewRadio(R) {
  const r = R.radio, locked = D.lock, F = D.F;
  const box = h('div', { class: 'box' + (!R.enabled ? ' greyed' : '') + (R.overflow && R.enabled ? ' overflow' : '') + (R.rf_off ? ' rfoff' : '') });
  box.append(h('div', { class: 'boxhead' },
    h('h2', {}, `RADIO ${r + 1}`), h('span', { class: 'badge' }, R.card),
    R.rf_off ? h('span', { class: 'badge rfoff', title: R.enabled_applied ? 'The system RF switch is off' : 'This radio is switched off' }, 'RF OFF') : null,
    R.enabled !== R.enabled_applied ? h('span', { class: 'staged' }, 'staged') : null,
    h('span', { class: 'sp' }),
    F.pairing ? h('button', { class: 'btn small', disabled: !R.enabled_applied, title: 'Start IR pairing for this radio', onclick: () => tryOp('pair', { radio: r }) }, 'Pair') : null,
    F.rf_switch ? h('button', { class: 'switch' + (R.enabled ? ' on' : ''), disabled: locked, title: R.enabled ? 'On: carrier on air' : 'Off: no carrier', onclick: () => tryOp('radio_enabled', { radio: r, on: !R.enabled }) }) : null));
  if (!R.enabled) box.append(h('div', { class: 'muted small' }, 'Off: no carrier. The mixes stay here, off air; their packs lose audio.'));
  box.append(freqBlock(R), h('div', { class: 'row boxhead2', style: 'margin:4px 0 6px' },
    F.tx_power ? [h('span', { class: 'k' }, 'Power'), h('select', { onchange: (e) => tryOp('set_power', { radio: r, mw: +e.target.value }) },
      [1, 10, 25, 50, 100].map((p) => h('option', { value: p, selected: p === R.power_mw }, `${p} mW`)))] : null,
    h('span', { class: 'sp' }), h('span', { class: 'k' }, 'Edges'), h('span', { class: 'num' + (R.edge_ok ? '' : ' red'), title: 'occupied edges: frequency ± width/2' }, R.edges)));
  for (const w of R.warnings) box.append(h('div', { class: 'advice' }, `! ${w} (advice; you may keep it)`));
  // slot meter: the box fills by slots (spec §2.1)
  const bar = h('div', { class: 'slotbar' });
  for (let i = 0; i < Math.max(R.max_slots, R.slots); i++) bar.append(h('i', { class: i < R.slots ? (i < R.max_slots && R.fits ? 'used' : 'over') : '' }));
  box.append(h('div', { class: 'slotmeter' },
    h('div', { class: 'row small' }, h('span', {}, `${R.slots} of ${R.max_slots} slots`), h('span', { class: 'sp' }),
      h('span', { class: 'muted', title: 'audio channels per MHz of this radio now (stereo counts 2)' }, `${R.density} ch/MHz`)), bar));
  if (R.overflow) {
    box.append(h('div', { class: 'cardmsg' }, h('div', { class: 'red' }, R.overflow),
      h('div', { class: 'row', style: 'margin-top:6px' }, h('span', { class: 'muted small sp' }, 'Nothing moves by itself. Drag mixes out, or:'),
        h('button', { class: 'btn small', disabled: locked, onclick: () => tryOp('overflow_to_parked', { radio: r }) }, 'Move the last ones to Deactivated'))));
  }
  if (R.above_advertised) box.append(h('div', { class: 'note' }, 'Above the advertised 2 stereo mixes per radio.'));
  const list = h('div', { class: 'mixlist' });
  for (const id of R.mixes) list.append(viewMix(D.mixes[id], { radio: r }));
  for (let i = R.max_slots - R.slots; i > 0; i--) list.append(h('div', { class: 'free' }, '(free)'));
  dropZone(list, r);
  box.append(list, addRow(r, R.add_mono, R.add_stereo));
  return box;
}

// Frequency at the top of the box: the value (click to type, any kHz), Group and Ch dropdowns.
// A change is staged and goes through Apply (Jacob 2026-10-16).
const groupPick = {}; // radio -> group shown in the dropdown before a channel is picked
function freqBlock(R) {
  const r = R.radio, F = R.freq_ui, locked = D.lock;
  const val = h('button', { class: 'freqval', disabled: locked, title: locked ? 'Locked' : 'Click to type a frequency' },
    h('span', { class: 'freq num' }, R.freq_mhz), h('span', { class: 'muted small' }, ' MHz'));
  val.addEventListener('click', () => {
    const inp = h('input', { type: 'text', inputMode: 'decimal', class: 'freqin', value: R.freq_mhz }), msg = h('div', { class: 'small red' });
    const commit = () => {
      const khz = Math.round(parseFloat(inp.value) * 1000);
      const why = !(khz > 100000) ? 'Type MHz, e.g. 476.300'
        : khz < F.min_khz ? `Low edge under 470.000 MHz: at ${F.width_khz / 1000} MHz wide the lowest is about ${mhz(F.min_khz)}` : '';
      if (why) { msg.textContent = why; inp.focus(); return; }
      inp.blur();
      tryOp('set_freq', { radio: r, khz });
    };
    inp.addEventListener('keydown', (e) => { if (e.key === 'Enter') commit(); if (e.key === 'Escape') { inp.blur(); render(true); } });
    inp.addEventListener('blur', () => setTimeout(() => render(true), 150));
    val.replaceWith(h('div', {}, inp, msg));
    inp.focus();
  });
  let sel = null;
  if (F.groups.length) {
    const g = F.groups.find((x) => x.name === (groupPick[r] || F.group)) || F.groups[0];
    const gs = h('select', { disabled: locked, title: 'Group: frequencies that work together across the band', onchange: (e) => { groupPick[r] = e.target.value; render(true); } },
      F.groups.map((x) => h('option', { value: x.name, selected: x.name === g.name }, `${x.name} (${x.n})`)));
    const cs = h('select', { disabled: locked, title: 'Channel of the group', onchange: (e) => { delete groupPick[r]; tryOp('set_freq', { radio: r, khz: +e.target.value, group: g.name }); } });
    if (!g.channels.some((c) => c.khz === R.freq_khz)) cs.append(h('option', { value: '', selected: true, disabled: true }, '—'));
    for (const c of g.channels) {
      cs.append(h('option', { value: c.khz, selected: c.khz === R.freq_khz, disabled: !!c.edge, class: c.red ? 'redopt' : '' }, `ch${c.ch}  ${c.mhz}${c.edge ? ' (under 470)' : c.red ? ' ! ' + c.red : ''}`));
    }
    sel = h('div', { class: 'row' }, h('span', { class: 'k' }, 'Group'), gs, h('span', { class: 'k' }, 'Ch'), cs);
  }
  return h('div', { class: 'freqtop' },
    h('div', { class: 'row wrap' }, h('span', { class: 'k' }, 'Frequency'), val,
      R.freq_khz !== R.freq_applied_khz ? h('span', { class: 'staged' }, `staged (was ${mhz(R.freq_applied_khz)})`) : null,
      h('span', { class: 'sp' }), sel, h('button', { class: 'btn small ghost', disabled: locked, onclick: () => pickerDialog(r) }, 'All…')),
    h('div', { class: 'muted small' }, R.group_ch ? `${R.group_ch}${F.table ? ' · ' + F.table : ''}` : `hand entry (not a channel of ${F.table || 'a table'})`),
    !R.edge_ok ? h('div', { class: 'red small' }, 'Low edge under 470.000 MHz in this mode: Apply refuses this frequency') : null);
}
function addRow(to, monoWhy, stereoWhy) {
  const locked = D.lock, why = [monoWhy && `Mono: ${monoWhy}`, stereoWhy && `Stereo: ${stereoWhy}`].filter(Boolean).join(' · ');
  const b = (w, t, n, y) => h('button', { class: 'btn small', disabled: locked || !!y, title: y || `Add a ${n} mix`, onclick: () => tryOp('add_mix', { to, width: w }) }, t);
  return h('div', { class: 'addrow' }, b('Mo', '+ Mono', 'mono (1 slot)', monoWhy), b('St', '+ Stereo', 'stereo (2 slots)', stereoWhy), why ? h('span', { class: 'why' }, why) : null);
}
function viewParked() {
  const list = h('div', { class: 'mixlist' }), full = freeId() == null ? 'every mix definition is in use' : null;
  for (const id of D.parked) list.append(viewMix(D.mixes[id], { parked: true }));
  if (!D.parked.length) list.append(h('div', { class: 'free' }, 'Drag a mix here to take it off air.'));
  dropZone(list, 'parked');
  return h('div', { class: 'parked' },
    h('div', { class: 'row' }, h('h2', {}, 'DEACTIVATED'), h('span', { class: 'muted small' }, 'not on air; names, inputs and levels kept')),
    list, addRow(null, full, full));
}

// ---- drag and drop (staged; the rack refuses a drop that does not fit, never re-packs)
let dragId = null;
function dropZone(list, to) {
  let line = null;
  const clear = () => { list.classList.remove('dropping'); if (line) line.remove(); line = null; };
  const indexAt = (y) => {
    const rows = [...list.querySelectorAll(':scope > .mix')].filter((e) => +e.dataset.id !== dragId);
    let i = 0;
    for (const e of rows) { const b = e.getBoundingClientRect(); if (y > b.top + b.height / 2) i++; }
    return { i, rows };
  };
  list.addEventListener('dragover', (e) => {
    if (dragId == null || D.lock) return;
    e.preventDefault();
    list.classList.add('dropping');
    const { i, rows } = indexAt(e.clientY);
    if (!line) line = h('div', { class: 'dropline' });
    if (i < rows.length) rows[i].before(line);
    else if (rows.length) rows[rows.length - 1].after(line);
    else list.prepend(line);
  });
  list.addEventListener('dragleave', (e) => { if (!list.contains(e.relatedTarget)) clear(); });
  list.addEventListener('drop', (e) => {
    e.preventDefault();
    const { i } = indexAt(e.clientY), id = dragId;
    clear();
    dragId = null;
    if (id != null) moveMix(id, to, i);
  });
}
function moveMix(id, to, index) {
  const m = D.mixes[id], fromR = /^R(\d)/.exec(m.where);
  op('move_mix', { mix: id, to, index }).then(() => {
    if (fromR && to !== 'parked' && +fromR[1] - 1 !== to) toast(`Packs listening to ${m.name} on Radio ${fromR[1]} will lose it.`);
  }).catch(() => {});
}

// ---- one mix row (spec §2.2)
function viewMix(m, where) {
  const locked = D.lock, st = m.width === 'St';
  // draggable only while the handle is held: a draggable row would take the mouse from its
  // text fields (no caret placement, no double-click select)
  const row = h('div', { class: 'mix' + (st ? ' st' : ''), 'data-id': m.id });
  row.addEventListener('dragstart', (e) => { dragId = m.id; row.classList.add('dragging'); e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', String(m.id)); });
  row.addEventListener('dragend', () => { row.classList.remove('dragging'); row.draggable = false; dragId = null; });
  const handle = h('span', { onpointerdown: () => { if (!locked) row.draggable = true; }, onpointerup: () => (row.draggable = false), class: 'handle' + (locked ? ' off' : ''), title: locked ? 'Locked' : 'Drag to reorder or move; or use the menu', onclick: (e) => rowMenu(e, m, where) }, '∷');
  const wtag = h('button', { class: 'wtag' + (st ? ' st' : ''), disabled: locked, title: st ? 'Stereo, 2 slots. Click: make mono (staged)' : 'Mono, 1 slot. Click: make stereo (staged)',
    onclick: () => tryOp('set_width', { mix: m.id, width: st ? 'Mo' : 'St' }) }, m.width);
  const name = h('input', { type: 'text', class: 'name', value: m.name, maxLength: 8, spellcheck: false, title: '8 characters: A-Z a-z 0-9 space -' });
  name.addEventListener('input', () => name.classList.toggle('badname', !NAME_RE.test(name.value.trim())));
  name.addEventListener('change', () => { const v = name.value.trim(); if (v !== m.name) op('set_name', { mix: m.id, name: v }).catch(() => (name.value = m.name)); });
  name.addEventListener('keydown', (e) => { if (e.key === 'Enter') name.blur(); if (e.key === 'Escape') { name.value = m.name; name.blur(); } });
  const level = h('input', { type: 'range', min: -60, max: 10, step: 0.5, value: m.level_db <= -90 ? -60 : m.level_db, title: 'Mix level (master)' });
  const lv = h('span', { class: 'num' }, fmtDb(m.level_db)), db = () => (+level.value <= -60 ? -90 : +level.value);
  let lt = 0;
  // while dragged: the newest level (the rack keeps the latest); the release is checked
  level.addEventListener('input', () => { lv.textContent = fmtDb(db()); clearTimeout(lt); lt = setTimeout(() => send({ op: 'set', path: `/mixes/${m.id}/master/gain_db`, value: db() }), 40); });
  level.addEventListener('change', () => tryOp('set_level', { mix: m.id, db: db() }));
  row.append(handle, wtag, name, inputPicker(m), h('div', { class: 'lvl' }, level, lv),
    h('div', { class: 'btns' },
      h('button', { class: 'mb mute' + (m.mute ? ' on' : ''), title: 'Mute', onclick: () => tryOp('set_mute', { mix: m.id, on: !m.mute }) }, 'M'),
      D.F.cue ? h('button', { class: 'mb cue', title: 'Headphone cue', html: SVG.phones }) : null,
      h('button', { class: 'mb', title: 'Move, width, delete', onclick: (e) => rowMenu(e, m, where) }, '⋯')),
    h('div', { class: 'meter', 'data-meter': m.id }, (st ? [0, 1] : [0]).map(() => h('div', { class: 'bar' }, h('i')))));
  return row;
}

// Input dropdown: inputs by slot, pairs for a stereo mix, a split L / R (spec §2.2).
function inputPicker(m) {
  const st = m.width === 'St', groups = new Map();
  for (const o of st ? D.options.stereo : D.options.mono) { if (!groups.has(o.group)) groups.set(o.group, []); groups.get(o.group).push(o); }
  const sel = h('select', { title: m.input_text }, h('option', { value: 'none', selected: m.input_value === 'none' }, 'None'));
  let found = m.input_value === 'none';
  for (const [g, list] of groups) sel.append(h('optgroup', { label: g }, list.map((o) => { const s = o.value === m.input_value; found ||= s; return h('option', { value: o.value, selected: s }, o.label); })));
  if (st) sel.append(h('option', { value: '__split', selected: m.input_value.startsWith('split:') }, 'Split L / R…'));
  if (!found && !m.input_value.startsWith('split:')) sel.append(h('option', { value: m.input_value, selected: true, disabled: true }, m.input_text));
  sel.addEventListener('change', () => (sel.value === '__split' ? splitDialog(m) : tryOp('set_input', { mix: m.id, input: sel.value })));
  return h('div', { class: 'inp', title: m.input_text }, sel);
}
function splitDialog(m) {
  const mk = () => h('select', {}, D.options.mono.map((o) => h('option', { value: o.value }, o.label)));
  const l = mk(), r = mk();
  if (D.options.mono[1]) r.value = D.options.mono[1].value;
  openDlg(h('div', { class: 'box2' }, h('h2', {}, `${m.name}: split input`), h('p', { class: 'muted' }, 'Any two inputs, left and right.'),
    h('div', { class: 'row' }, h('span', { style: 'width:20px' }, 'L'), l), h('div', { class: 'row', style: 'margin-top:8px' }, h('span', { style: 'width:20px' }, 'R'), r),
    acts(['Cancel', closeDlg], ['Set', () => { closeDlg(); tryOp('set_input', { mix: m.id, input: `split:${l.value}|${r.value}` }); }, 'primary'])));
}
const acts = (...bs) => h('div', { class: 'acts' }, bs.map(([t, f, c, dis]) => h('button', { class: 'btn' + (c ? ' ' + c : ''), onclick: f, disabled: dis }, t)));

// Row menu: the phone's way to move (spec §10.2) and the width / delete actions.
function rowMenu(e, m, where) {
  e.stopPropagation();
  closeMenu();
  const locked = D.lock, r = where.radio, list = r != null ? D.radios.find((x) => x.radio === r).mixes : D.parked;
  const pos = list.indexOf(m.id), to = r != null ? r : 'parked';
  const mk = (t, fn, dis) => h('button', { disabled: locked || dis, onclick: () => { closeMenu(); fn(); } }, t);
  const menu = h('div', { class: 'menu' },
    mk('Move up', () => moveMix(m.id, to, pos - 1), pos <= 0),
    mk('Move down', () => moveMix(m.id, to, pos + 1), pos >= list.length - 1),
    h('hr'),
    D.radios.filter((R) => R.radio !== r && (where.parked || D.radios.length > 1)).map((R) => mk(`Move to Radio ${R.radio + 1}`, () => moveMix(m.id, R.radio, 99))),
    where.parked ? null : mk('Deactivate', () => moveMix(m.id, 'parked', 99)),
    h('hr'),
    mk(m.width === 'St' ? 'Make mono' : 'Make stereo', () => tryOp('set_width', { mix: m.id, width: m.width === 'St' ? 'Mo' : 'St' })),
    mk('Delete…', () => deleteDialog(m)),
    locked ? h('div', { class: 'muted small', style: 'padding:6px 10px' }, 'Locked: unlock to move, change width or delete') : null);
  document.body.append(menu);
  const b = e.target.getBoundingClientRect();
  menu.style.left = Math.min(b.left, innerWidth - 220) + 'px';
  menu.style.top = Math.min(b.bottom + 4, innerHeight - menu.offsetHeight - 8) + 'px';
  setTimeout(() => document.addEventListener('click', closeMenu, { once: true }), 0);
}
function deleteDialog(m) {
  openDlg(h('div', { class: 'box2' }, h('h2', {}, `Delete ${m.name}?`),
    h('p', { class: 'muted' }, `The delete is staged: ${m.on_air ? 'it leaves the air when you apply, and its packs lose it' : 'it goes when you apply'}. Discard or Undo brings it back.`),
    acts(['Cancel', closeDlg], ['Delete', () => { closeDlg(); tryOp('delete_mix', { mix: m.id }); }, 'danger'])));
}
function closeMenu() { for (const m of document.querySelectorAll('.menu, .pop')) m.remove(); }

// ---------------------------------------------------------------- dialogs
function openDlg(content) { const d = $('#dlg'); d.replaceChildren(content); d.hidden = false; }
function closeDlg() { $('#dlg').hidden = true; $('#dlg').replaceChildren(); }
$('#dlg').addEventListener('click', (e) => { if (e.target.id === 'dlg') closeDlg(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') { closeDlg(); closeMenu(); } });

function reviewDialog() {
  const s = D.summary, ul = (c, t, xs) => (xs.length ? h('div', {}, h('b', { class: c }, t), h('ul', { class: c }, xs.map((w) => h('li', {}, w)))) : null);
  openDlg(h('div', { class: 'box2' }, h('h2', {}, 'Apply to the air?'),
    h('table', { class: 'sumtab' }, s.changes.map((l) => h('tr', {}, h('td', { colSpan: 2 }, l))), s.lines.map((l) => h('tr', {}, h('td', {}, l.k), h('td', {}, l.v)))),
    ul('warn', 'Warnings', s.warnings), ul('bad', 'Apply is refused until:', s.blocking),
    h('div', { class: 'muted small' }, 'Applies now, when you press Apply: a radio changes its mixes first, then its frequency. Undo restores the air settings from before.'),
    acts(['Cancel', closeDlg], ['Apply', () => { closeDlg(); op('apply', { follow: [] }).then(() => toast('Applied', true)).catch(() => {}); }, 'primary', !s.can_apply])));
}

// Group/Ch picker (spec §5.1): groups on the left, the chosen group's channels (across the
// band) on the right. Red = advice; every channel stays selectable except under the 470 MHz edge.
async function pickerDialog(r) {
  CP[r] = await get('chanplan?carrier=' + r).catch(() => CP[r]);
  build();
  const R = D.radios.find((x) => x.radio === r), F = R.freq_ui, groups = F.groups;
  let chosen = R.freq_khz;
  let gi = groups.findIndex((g) => g.name === (groupPick[r] || F.group) && g.channels.some((c) => c.khz === chosen));
  if (gi < 0) gi = Math.max(0, groups.findIndex((g) => g.channels.some((c) => c.khz === chosen)));
  const typed = h('input', { type: 'text', inputMode: 'decimal', placeholder: 'MHz', style: 'width:120px' });
  const glist = h('div', { class: 'glist' }), list = h('div', { class: 'chlist' });
  const fill = () => {
    glist.replaceChildren(...groups.map((g, i) => h('div', { class: 'g' + (i === gi ? ' sel' : ''), onclick: () => { gi = i; fill(); } }, h('b', {}, g.name), h('div', { class: 'muted small' }, `${g.n} ch · ${g.span}`))));
    list.replaceChildren(...(groups[gi] ? groups[gi].channels : []).map((c) => h('div', {
      class: 'ch' + (c.red || c.edge ? ' isred' : '') + (c.edge ? ' dis' : '') + (c.khz === chosen ? ' sel' : ''), onclick: () => { if (!c.edge) { chosen = c.khz; typed.value = ''; fill(); } },
    }, h('span', {}, `ch${c.ch}`), h('span', { class: 'mhz num' }, c.mhz), h('span', { class: 'ad small' }, [c.current ? 'current' : '', c.red, c.edge].filter(Boolean).join(' · ')))));
  };
  fill();
  openDlg(h('div', { class: 'box2' },
    h('div', { class: 'row' }, h('h2', { class: 'sp' }, `Radio ${r + 1} frequency`), h('span', { class: 'muted small' }, `${D.region} · ${F.table || 'no table'}`)),
    groups.length ? h('div', { class: 'pk' }, glist, list) : h('p', { class: 'muted' }, 'No channel plan for this radio in this region: type a frequency.'),
    h('div', { class: 'row' }, h('span', { class: 'muted' }, 'Or type MHz'), typed),
    h('div', { class: 'small', style: 'margin-top:8px' }, h('span', { class: 'red' }, 'Red'), h('span', { class: 'muted' }, ' = advice. You can still choose it. Nothing retunes by itself; the change goes through Apply.')),
    acts(['Cancel', closeDlg], ['Choose', () => {
      const v = typed.value ? Math.round(parseFloat(typed.value) * 1000) : chosen;
      if (!(v > 100000)) return toast('Type a frequency in MHz');
      closeDlg();
      tryOp('set_freq', { radio: r, khz: v, group: !typed.value && groups[gi] ? groups[gi].name : undefined });
    }, 'primary'])));
}
// Presets (spec §6): the whole setup; a recall is staged (frequencies only when asked) and goes
// through Apply with its summary.
function presetsDialog() {
  const name = h('input', { type: 'text', placeholder: 'Preset name', maxLength: 16 });
  const label = (k) => label0(radios()[0], k);
  const rows = S.presets.map((p) => h('div', { class: 'row', style: 'padding:8px 0;border-top:1px solid var(--line)' },
    h('div', { class: 'sp' }, h('b', {}, p.name), h('div', { class: 'muted small' }, `${label(p.link_mode)} · ${p.freq_khz.filter((k, c) => S.carriers[c].radio).map(mhz).join(' / ')} MHz`)),
    h('button', { class: 'btn small', disabled: D.lock, title: D.lock ? 'Locked: unlock to recall a preset' : '', onclick: () => recallDialog(p) }, 'Recall…'),
    h('button', { class: 'btn small ghost', onclick: () => action('preset_delete', { id: p.id }).then(load).then(presetsDialog).catch(() => {}) }, 'Delete')));
  openDlg(h('div', { class: 'box2' }, h('h2', {}, 'Presets'),
    h('div', { class: 'muted small' }, 'A preset holds the whole setup: mode, mixes on radios, Deactivated, names, inputs, levels and frequencies. A recall is staged and goes through Apply.'),
    rows.length ? rows : h('p', { class: 'muted' }, 'No presets yet.'),
    h('div', { class: 'row', style: 'margin-top:10px' }, name,
      h('button', { class: 'btn', onclick: () => action('preset_store', { name: name.value.trim() }).then(load).then(() => { toast('Preset saved', true); presetsDialog(); }).catch(() => {}) }, 'Save current (applied) setup')),
    acts(['Close', closeDlg])));
}
function recallDialog(p) {
  const a = h('input', { type: 'radio', name: 'rf', checked: true }), b = h('input', { type: 'radio', name: 'rf' });
  openDlg(h('div', { class: 'box2' }, h('h2', {}, `Recall "${p.name}"?`),
    h('label', { class: 'row' }, a, 'Apply on current frequencies (default)'),
    h('label', { class: 'row', style: 'margin-top:6px' }, b, `Also restore frequencies (${p.freq_khz.filter((k, c) => S.carriers[c].radio).map(mhz).join(' / ')} MHz)`),
    h('div', { class: 'muted small', style: 'margin-top:8px' }, 'Then the Apply summary, as for any change.'),
    acts(['Cancel', closeDlg], ['Recall', () => action('preset_recall', { id: p.id, frequencies: b.checked }).then(() => { build(); reviewDialog(); }).catch(() => {}), 'primary'])));
}

$('#lock').addEventListener('click', () => {
  if (!D) return;
  if (!D.lock) return tryOp('lock', { on: true });
  openDlg(h('div', { class: 'box2' }, h('h2', {}, 'Unlock air settings?'),
    h('p', { class: 'muted' }, 'Mode, mixes on radios, order, width, radio on/off and frequencies become editable. Names, inputs and levels work while locked. It stays unlocked until you lock it; it relocks on reboot.'),
    acts(['Cancel', closeDlg], ['Unlock', () => { closeDlg(); tryOp('lock', { on: false }); }, 'primary'])));
});
// the system RF switch: at once (not staged), with confirm; refused while locked
$('#rfsys').addEventListener('click', () => {
  if (!D || D.lock) return;
  const on = S.system.rf_on === false;
  const go = () => { closeDlg(); call({ op: 'set', path: '/system/rf_on', value: on, confirm: true }).catch(() => render(true)); };
  openDlg(h('div', { class: 'box2' }, h('h2', {}, on ? 'Turn RF back on?' : 'Turn RF off for every radio?'),
    h('p', { class: 'muted' }, on ? 'Every radio switched on goes back on air at once (a radio switched off on its own stays off).' : 'Every radio stops transmitting at once: packs lose audio. Each radio keeps its own switch, so turning this back on restores exactly what was on.'),
    acts(['Cancel', closeDlg], [on ? 'RF on' : 'RF off', go, 'primary'])));
});
$('#undo').addEventListener('click', () => op('undo').then(() => { build(); reviewDialog(); }).catch(() => {}));

// ---------------------------------------------------------------- Matrix tab (spec §3)
let mxFilter = '', mxUsed = pref.get('mxUsed', false);
function viewMatrix() {
  const cols = [];
  for (const R of D.radios) for (const id of R.mixes) cols.push({ m: D.mixes[id], where: `R${R.radio + 1}`, off: !R.on_air });
  for (const id of D.parked) cols.push({ m: D.mixes[id], where: 'off', off: true });
  const t = h('table', { class: 'mx' }), h1 = h('tr', {}, h('th', { class: 'rowh', rowSpan: 2 }, 'Inputs \\ mixes')), h2 = h('tr');
  for (const c of cols) {
    const st = c.m.width === 'St', off = c.off ? 'off' : '';
    h1.append(h('th', { colSpan: st ? 2 : 1, class: off }, `${c.m.name} (${c.where})`,
      st ? h('button', { class: 'linkbtn' + (c.m.linked ? '' : ' un'), title: c.m.linked ? 'Linked: picking an input of a linked pair picks its partner for the other side. Click to unlink.' : 'Unlinked: L and R are picked freely. Click to link.',
        html: c.m.linked ? SVG.link : SVG.unlink, onclick: () => tryOp('matrix_link', { mix: c.m.id, on: !c.m.linked }) }) : null));
    h2.append(...(st ? ['L', 'R'] : ['M']).map((x) => h('th', { class: off }, x)));
  }
  t.append(h('thead', {}, h1, h2));
  const body = h('tbody'), used = new Set(cols.flatMap((c) => c.m.routes.map((x) => x.input)));
  const ncols = 1 + cols.reduce((n, c) => n + (c.m.width === 'St' ? 2 : 1), 0);
  let group = null;
  for (const i of S.inputs) {
    const id = i.id, first = id % 2 === 0 && partner(id) === id + 1, linked = pairLinked(id);
    if ((mxUsed && !used.has(id)) || (mxFilter && !i.name.toLowerCase().includes(mxFilter.toLowerCase()))) continue;
    if (slotName(id) !== group) { group = slotName(id); body.append(h('tr', { class: 'grp' }, h('td', { colSpan: ncols }, group))); }
    const tr = h('tr', { class: linked ? (first ? 'pairtop' : 'pairbot') : '' }, h('th', { class: 'rowh' }, i.name,
      first ? h('button', { class: 'linkbtn' + (linked ? '' : ' un'), title: linked ? 'Linked input pair: click to unlink' : 'Link with the next input as a stereo pair', html: linked ? SVG.link : SVG.unlink, onclick: () => tryOp('input_link', { row: id, on: !linked }) }) : null,
      i.active ? null : h('span', { class: 'warn' }, ' no signal lock')));
    for (const c of cols) {
      for (const side of c.m.width === 'St' ? ['L', 'R'] : ['M']) {
        const on = c.m.routes.some((x) => x.input === id && x.side === side);
        tr.append(h('td', { class: c.off ? 'off' : '' }, h('button', { class: 'cell' + (on ? ' on' : ''), title: `${i.name} → ${c.m.name}${side === 'M' ? '' : ' ' + side}`,
          onclick: () => tryOp('matrix_route', { mix: c.m.id, input: id, side, on: !on }) }, on ? '●' : '·')));
      }
    }
    body.append(tr);
  }
  t.append(body);
  const filter = h('input', { type: 'text', placeholder: 'Filter inputs', value: mxFilter, style: 'width:160px' });
  filter.addEventListener('input', () => { mxFilter = filter.value; $('.mxwrap').replaceWith(viewMatrix().querySelector('.mxwrap')); });
  return h('div', {},
    h('div', { class: 'row wrap', style: 'margin-bottom:10px' },
      h('b', {}, 'Matrix'), h('span', { class: 'muted small' }, 'Routing only: each output column takes one input; click a cell to pick it (click again to clear). Levels are on the Mixes tab. Live, no Apply.'),
      h('span', { class: 'sp' }), filter,
      h('label', { class: 'row small' }, h('input', { type: 'checkbox', checked: mxUsed, onchange: (e) => { mxUsed = e.target.checked; pref.set('mxUsed', mxUsed); render(true); } }), 'Only inputs in use')),
    h('div', { class: 'mxwrap' }, t),
    h('p', { class: 'muted small' }, 'A linked stereo mix takes a linked input pair: L gets the pair\'s left input and R its right input, whichever of the two you click. Unlinked, L and R are picked freely. Columns follow the radio boxes, then Deactivated (greyed).'));
}

// ---------------------------------------------------------------- Scan tab (spec §5.2)
// Shown only when /features/scan is on: per-channel RSSI from GET /api/v1/scan, display only
// (no ranking, nothing picked for you); a click stages that frequency, through Apply.
let scanRadio = 0, scanData = null;
function viewScan() {
  const cv = h('canvas', { class: 'scan', id: 'scancv' });
  cv.addEventListener('click', (e) => {
    if (D.lock || !scanData) return toast('Locked: unlock to pick a frequency');
    const x = (e.offsetX - 40) / (cv.clientWidth - 48);
    tryOp('set_freq', { radio: scanRadio, khz: Math.round(scanData.lo_khz + x * (scanData.hi_khz - scanData.lo_khz)) });
  });
  setTimeout(scanData ? drawScan : fetchScan, 0);
  return h('div', {},
    h('div', { class: 'row wrap', style: 'margin-bottom:10px' }, h('b', {}, 'Scan'),
      h('span', { class: 'seg' }, D.radios.map((R) => h('button', { class: scanRadio === R.radio ? 'on' : '', onclick: () => { scanRadio = R.radio; scanData = null; render(true); } }, `Radio ${R.radio + 1}`))),
      h('span', { class: 'sp' }), h('button', { class: 'btn', onclick: fetchScan }, 'Scan again')),
    h('div', { class: 'scanwrap' }, cv, h('div', { class: 'muted small' }, 'The scan stops this radio\'s audio while it runs, then returns it to its frequency. Display only: no ranking, no best channel, nothing picked for you. A click stages that frequency for Apply.')));
}
async function fetchScan() {
  try { scanData = await get('scan?carrier=' + scanRadio); } catch { scanData = null; return toast('The scan did not run'); }
  drawScan();
}
function drawScan() {
  const cv = $('#scancv');
  if (!cv || !scanData) return;
  const dpr = devicePixelRatio || 1, W = cv.clientWidth, H = cv.clientHeight, g = cv.getContext('2d'), d = scanData.dbm;
  cv.width = W * dpr; cv.height = H * dpr; g.scale(dpr, dpr);
  const X = (i) => 40 + (i / Math.max(1, d.length - 1)) * (W - 48), Y = (v) => 8 + ((-30 - v) / 80) * (H - 30);
  g.fillStyle = '#8b95a3'; g.font = '11px system-ui';
  for (let v = -40; v >= -110; v -= 20) g.fillText(String(v), 4, Y(v) + 4);
  g.fillText(mhz(scanData.lo_khz), 40, H - 6); g.fillText(mhz(scanData.hi_khz), W - 60, H - 6);
  // one neutral colour for the measurement: no threshold colouring
  g.strokeStyle = '#c9d1d9'; g.beginPath();
  d.forEach((v, i) => (i ? g.lineTo(X(i), Y(v)) : g.moveTo(X(i), Y(v))));
  g.stroke();
}

// ---------------------------------------------------------------- System tab
// The rack's settings: network, name, password, front panel, about. Writes go through
// /api/v1/config/* (the rack keeps them in its settings store); every client hears the result.
// Drafts live in SD so a re-render (any change on the rack) keeps what is being typed.
const SD = {};
let netInfo = null, netAsked = 0;
const loadedAt = performance.now();
const ipRe = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/;
function fetchNet() {
  netAsked = performance.now();
  get('config/network').then((x) => { netInfo = x; if (tab === 'system') render(); }).catch(() => {});
}
function fmtUp(s) {
  const d = Math.floor(s / 86400), hh = Math.floor((s % 86400) / 3600), mm = Math.floor((s % 3600) / 60);
  return (d ? d + ' d ' : '') + hh + ' h ' + String(mm).padStart(2, '0') + ' min';
}
function draft(k, v) { if (!(k in SD)) SD[k] = v; return SD[k]; }
const field = (label, input, note) => h('label', { class: 'fld' }, h('span', { class: 'k' }, label), input, note ? h('span', { class: 'muted small' }, note) : null);
function textIn(k, v, props) {
  return h('input', Object.assign({ type: 'text', value: draft(k, v), oninput: (e) => (SD[k] = e.target.value) }, props || {}));
}
function viewSystem() {
  const sy = S.system, nw = sy.network, F = D.F, kv = (k, v) => h('tr', {}, h('td', {}, k), h('td', {}, v));
  if (!netInfo || performance.now() - netAsked > 5000) fetchNet();
  const trial = netInfo && netInfo.trial;
  return h('div', {},
    trial ? trialBanner(trial) : null,
    h('div', { class: 'cards2' },
      netCard(nw),
      h('div', { class: 'card' }, h('h3', {}, 'Rack name'),
        field('Name', textIn('name', sy.name, { maxLength: 16 }), `Host name: ${nw.hostname} (DHCP host name; ${nw.hostname}.local once the rack answers mDNS)`),
        acts(['Save', () => saveSystem({ name: SD.name }), 'primary'])),
      passwordCard(sy),
      panelCard(sy.panel),
      h('div', { class: 'card' }, h('h3', {}, 'About'),
        h('table', { class: 'flags' },
          kv('Model', sy.model), kv('Firmware', `${sy.firmware.version}${sy.firmware.build ? ' (' + sy.firmware.build + ')' : ''}`),
          kv('Serial', sy.serial), kv('MAC', nw.mac), kv('Uptime', fmtUp(sy.uptime_s + Math.round((performance.now() - loadedAt) / 1000))),
          kv('Region', h('span', {}, h('b', {}, D.region), h('span', { class: 'muted small' }, ' (read-only: channel-plan tables and limits)'))),
          kv('Radios', String(F.radios)))),
      h('div', { class: 'card' }, h('h3', {}, 'Clock source'),
        h('div', {}, h('b', {}, 'Internal'), h('span', { class: 'muted small' }, ' (locked to the radio)')),
        h('p', { class: 'muted small' }, 'External word clock and module clock sources come later.')),
      h('div', { class: 'card' }, h('h3', {}, 'On this rack'),
        h('table', { class: 'flags' }, Object.entries(F).filter(([k]) => k !== 'radios').map(([k, v]) => kv(k.replace('_', ' '), h('span', { class: 'badge ' + (v ? 'wmas' : 'off') }, v ? 'yes' : 'no')))),
        h('p', { class: 'muted small' }, 'From the rack (/features). A second radio shows once the rack detects it.')),
      h('div', { class: 'card' }, h('h3', {}, 'Modes'), h('table', { class: 'flags' }, D.modes.map((m) => kv(m.label, h('span', { title: m.latency_title }, `${m.latency} · ${m.mixes_per_radio}`))))),
      h('div', { class: 'card' }, h('h3', {}, 'Factory reset'),
        h('p', { class: 'muted small' }, 'Clears the rack name, password, network setting, presets, mix names and settings; the rack restarts. The radio frequency and the stream key stay.'),
        h('p', { class: 'warn' }, 'Not on this rack yet: the rack answers the factory_reset action "unsupported".'),
        acts(['Factory reset…', resetDialog, 'danger', true]))));
}
function netCard(nw) {
  const mode = draft('net_mode', !nw.enabled ? 'off' : nw.dhcp ? 'dhcp' : 'static');
  const pre = (m) => { const n = m.split('.').map(Number).reduce((a, x) => a * 256 + x, 0) >>> 0; let k = 0; while (k < 32 && n & (0x80000000 >>> k)) k++; return k; };
  const inUse = netInfo && netInfo.in_use;
  const sel = h('select', { onchange: (e) => { SD.net_mode = e.target.value; render(true); } },
    [['dhcp', 'DHCP (automatic)'], ['static', 'Static address'], ['off', 'Off (front panel only)']].map(([v, t]) => h('option', { value: v, selected: v === mode }, t)));
  const st = mode === 'static' ? h('div', {},
    field('Address / prefix', textIn('net_ip', nw.dhcp ? (inUse && inUse.address) || '' : `${nw.ip}/${pre(nw.netmask)}`, { placeholder: '192.168.1.50/24' })),
    field('Gateway', textIn('net_gw', nw.dhcp || nw.gateway === '0.0.0.0' ? '' : nw.gateway, { placeholder: 'none' })),
    field('Name server (DNS)', textIn('net_dns', nw.dns === '0.0.0.0' || nw.dhcp ? '' : nw.dns, { placeholder: 'none' }))) : null;
  return h('div', { class: 'card' }, h('h3', {}, 'Network'),
    h('table', { class: 'flags' },
      h('tr', {}, h('td', {}, 'Address'), h('td', {}, h('b', {}, (inUse && inUse.address) || nw.ip_now), inUse ? ` (${inUse.mode})` : '')),
      h('tr', {}, h('td', {}, 'MAC'), h('td', {}, nw.mac)),
      h('tr', {}, h('td', {}, 'Link'), h('td', {}, nw.link === 'down' ? 'down' : nw.link.replace('h', ' Mb/s half').replace('f', ' Mb/s full'))),
      inUse ? h('tr', {}, h('td', {}, 'Gateway / DNS'), h('td', {}, `${inUse.gateway || 'none'} / ${inUse.dns || 'none'}`)) : null,
      h('tr', {}, h('td', {}, 'Host name'), h('td', {}, nw.hostname))),
    field('Mode', sel), st,
    mode === 'off' ? h('p', { class: 'warn' }, 'Off: the rack stops answering on its Ethernet port. Only the front panel can confirm it or turn networking back on.') : null,
    h('p', { class: 'muted small' }, 'A change that moves the rack off this address is used for 60 s, then put back unless you confirm it from the new address (or on the front panel).'),
    acts(['Apply…', () => netDialog(mode), 'primary']));
}
function netDialog(mode) {
  const body = { mode, confirm: true };
  if (mode === 'static') {
    const [ip, len] = String(SD.net_ip || '').trim().split('/');
    if (!ipRe.test(ip || '') || !(+len >= 1 && +len <= 30)) return toast('Address: a.b.c.d/prefix, e.g. 192.168.1.50/24');
    body.address = `${ip}/${+len}`;
    for (const [k, v] of [['gateway', SD.net_gw], ['dns', SD.net_dns]]) {
      const s = String(v || '').trim();
      if (s && !ipRe.test(s)) return toast(`${k === 'dns' ? 'Name server' : 'Gateway'}: a.b.c.d, or empty for none`);
      body[k] = s || null;
    }
  }
  const what = mode === 'off' ? 'turn networking off' : mode === 'dhcp' ? 'use DHCP' : `use ${body.address}`;
  openDlg(h('div', { class: 'box2' }, h('h2', {}, 'Change the network?'),
    h('p', {}, `The rack will ${what}. If that moves it off the address you reached it on, this page loses it; the change is put back after 60 s unless confirmed from the new address or on the front panel.`),
    acts(['Cancel', closeDlg], ['Apply', async () => {
      closeDlg();
      try {
        const [code, j] = await rest('PUT', 'config/network', body);
        if (code === 200) { toast('Network setting stored', true); delete SD.net_mode; fetchNet(); return; }
        if (code !== 202) return code === 401 ? null : toast((j.error || {}).message || 'refused');
        trialDialog(body, j.hostname);
      } catch { toast('No answer from the rack'); }
    }, 'primary'])));
}
function trialDialog(body, host) {
  const ip = body.address ? body.address.split('/')[0] : null, url = ip ? `http://${ip}/#system` : null;
  openDlg(h('div', { class: 'box2' }, h('h2', {}, 'Confirm the new network setting'),
    body.mode === 'off' ? h('p', {}, 'Networking goes off in a second. Confirm it on the front panel within 60 s, or it comes back on.')
      : h('p', {}, 'In a second the rack moves. Within 60 s open it at its new address and press Confirm there, or it goes back to the old setting.'),
    url ? h('p', {}, h('a', { href: url, target: '_blank' }, url)) : null,
    body.mode === 'dhcp' ? h('p', { class: 'muted small' }, `The new address shows on the front panel (Network) and in the router's lease list under ${host}.`) : null,
    acts(['Close', closeDlg])));
}
function trialBanner(t) {
  const s = t.setting, what = s.mode === 'off' ? 'networking off' : s.mode === 'dhcp' ? 'DHCP' : s.address;
  return h('div', { class: 'cardmsg row wrap' },
    h('span', { class: 'sp' }, `A network change (${what}) is in use and goes back in ${t.revert_in_s} s unless confirmed.`),
    t.applied ? h('button', { class: 'btn primary small', onclick: async () => {
      try {
        const [code, j] = await rest('POST', 'config/network/confirm');
        if (code === 200) { toast('Network setting confirmed and stored', true); fetchNet(); } else if (code !== 401) toast((j.error || {}).message || 'refused');
      } catch { toast('No answer from the rack'); }
    } }, 'Confirm') : null);
}
async function saveSystem(body) {
  try {
    const [code, j] = await rest('PUT', 'config/system', body);
    if (code === 200) { toast('Saved', true); for (const k of ['name']) delete SD[k]; } else if (code !== 401) toast((j.error || {}).message || 'refused');
  } catch { toast('No answer from the rack'); }
}
function passwordCard(sy) {
  const pin = (k, ph) => h('input', { type: 'password', value: SD[k] || '', placeholder: ph, autocomplete: 'off', oninput: (e) => (SD[k] = e.target.value) });
  const go = async (password) => {
    const body = { password };
    if (sy.auth.enabled) body.current = SD.pw_cur || '';
    try {
      const [code, j] = await rest('PUT', 'config/auth', body);
      if (code === 200) {
        // a new password ends every session: this one logs in with it
        if (password) await rest('POST', 'login', { password });
        for (const k of ['pw_cur', 'pw_new', 'pw_new2']) delete SD[k];
        toast(password ? 'Password set' : 'Password cleared', true);
      } else toast((j.error || {}).message || 'refused');
      render(true);
    } catch { toast('No answer from the rack'); }
  };
  return h('div', { class: 'card' }, h('h3', {}, 'Password'),
    h('p', {}, sy.auth.enabled ? h('b', {}, 'Set: the rack\'s web page and API need the password.') : h('span', {}, h('b', {}, 'None'), h('span', { class: 'muted' }, ': anyone on this network can see and change the rack.'))),
    sy.auth.enabled ? field('Current password', pin('pw_cur', 'current')) : null,
    field('New password or PIN', pin('pw_new', '4 to 64 characters')), field('Again', pin('pw_new2', '')),
    h('p', { class: 'muted small' }, 'Sent in the clear on this network (the rack has no HTTPS). The front panel can set or clear it without the current one.'),
    acts(...[sy.auth.enabled ? ['Log out', () => rest('POST', 'logout').then(() => location.reload())] : null, sy.auth.enabled ? ['Clear password', () => go(null), 'danger'] : null, ['Set password', () => {
      if ((SD.pw_new || '') !== (SD.pw_new2 || '')) return toast('The two new passwords differ');
      go(SD.pw_new || '');
    }, 'primary']].filter(Boolean)));
}
function panelCard(p) {
  const b = draft('pb', p.brightness), to = draft('pt', p.timeout_s), lk = draft('pl', p.lock);
  const bl = h('span', {}, b + ' %');
  return h('div', { class: 'card' }, h('h3', {}, 'Front panel'),
    field('Brightness', h('div', { class: 'row' }, h('input', { type: 'range', min: 5, max: 100, value: b, oninput: (e) => { SD.pb = +e.target.value; bl.textContent = SD.pb + ' %'; } }), bl)),
    field('Dim after', h('select', { onchange: (e) => (SD.pt = +e.target.value) },
      [[0, 'Never'], [30, '30 s'], [60, '1 min'], [300, '5 min'], [900, '15 min'], [3600, '1 h']].map(([v, t]) => h('option', { value: v, selected: v === to }, t)))),
    h('label', { class: 'row' }, h('input', { type: 'checkbox', checked: lk, onchange: (e) => (SD.pl = e.target.checked) }), 'Lock the panel (it shows the state; settings changes on it are refused)'),
    acts(['Save', () => { saveSystem({ panel: { brightness: SD.pb, timeout_s: SD.pt, lock: SD.pl } }); for (const k of ['pb', 'pt', 'pl']) delete SD[k]; }, 'primary']));
}
function resetDialog() {
  let v = '';
  openDlg(h('div', { class: 'box2' }, h('h2', {}, 'Factory reset?'),
    h('p', {}, 'Every setting kept by the rack is cleared (name, password, network, presets, mix names and settings) and the rack restarts with DHCP. Audio stops while it restarts. The radio frequency and the stream key stay.'),
    h('p', {}, 'Type RESET to confirm:'), h('input', { type: 'text', oninput: (e) => (v = e.target.value) }),
    acts(['Cancel', closeDlg], ['Factory reset', () => {
      if (v !== 'RESET') return toast('Type RESET to confirm');
      closeDlg();
      action('factory_reset', {}, true).then(() => toast('Resetting: the rack restarts', true)).catch(() => {});
    }, 'danger'])));
}

// ---------------------------------------------------------------- Firmware tab
// Each part of the rack and how it is updated (/api/v1/firmware). The rack's M7 and M4 are one
// image; parts without an update path say so.
let fwInfo = null;
function viewFirmware() {
  if (!fwInfo) get('firmware').then((x) => { fwInfo = x; if (tab === 'firmware') render(); }).catch(() => toast('No firmware list from the rack'));
  const how = (u) => (u === 'usb' ? 'Over the rack\'s USB port' : u ? u : 'No update path yet');
  return h('div', { class: 'cards2' }, (fwInfo ? fwInfo.parts : []).map((p) => h('div', { class: 'card' }, h('h3', {}, p.name),
    h('table', { class: 'flags' },
      h('tr', {}, h('td', {}, 'Version'), h('td', {}, p.version ? h('b', {}, p.version + (p.build ? ` (${p.build})` : '')) : h('span', { class: 'muted' }, 'not reported'))),
      h('tr', {}, h('td', {}, 'Update'), h('td', {}, h('span', { class: 'badge ' + (p.update ? 'wmas' : 'off') }, how(p.update))))),
    h('p', { class: 'muted small' }, p.note))));
}

// ---------------------------------------------------------------- meters
// Binary meter frames (API.md §4): input peaks in the order of /inputs, then the mixes on air
// in id order (L, R or mono) after their master gain when the rack measures them; without, a
// mix's meter is its route's inputs through its level. Level code: dBFS = code / 2 - 127.5,
// 0 = silence. A meter at full scale (clipping, -0.5 dBFS or more) marks its bar for 2 s.
const CLIP_DB = -0.5, CLIP_HOLD_MS = 2000, clipUntil = new WeakMap();
function meters(b) {
  if (b[0] !== 0x4d || !S) return;
  const dbOf = (c) => (c ? c / 2 - 127.5 : -200), mx = {};
  let k = 10;
  for (let i = 0; i < b[6]; i++, k += 2) if (S.inputs[i]) IN[S.inputs[i].id] = dbOf(b[k]);
  if (b[7]) for (const x of S.mixes) if (x.carrier != null) mx[x.id] = (x.width === 'stereo' ? [0, 1] : [0]).map(() => ((k += 2), dbOf(b[k - 2])));
  if (!D || tab !== 'mixes' || document.hidden) return;
  for (const el of document.querySelectorAll('[data-meter]')) {
    const x = D.mixes[+el.dataset.meter];
    if (!x) continue;
    let v = mx[x.id];
    if (!v) {
      const [a, c] = x.route || [null, null], g = x.mute ? -200 : x.level_db, at = (i) => (i == null ? -200 : (IN[i] ?? -200) + g);
      v = x.width === 'St' ? [at(a ?? c), at(c ?? a)] : [Math.max(at(a), at(c))];
    }
    const now = performance.now();
    el.querySelectorAll('.bar > i').forEach((e, i) => {
      const bar = e.parentElement;
      e.style.width = Math.max(0, Math.min(100, ((v[i] + 60) / 60) * 100)) + '%';
      bar.style.setProperty('--mw', bar.clientWidth + 'px');
      if (v[i] >= CLIP_DB) clipUntil.set(bar, now + CLIP_HOLD_MS);
      bar.classList.toggle('clip', (clipUntil.get(bar) || 0) > now);
    });
  }
}

document.addEventListener('click', () => { for (const l of document.querySelectorAll('.modelist')) l.hidden = true; });
addEventListener('hashchange', () => { tab = (location.hash || '#mixes').slice(1); closeMenu(); render(); });
// with a password set (info.auth) and no session: the login first
(async () => {
  try {
    const i = await (await fetch('/api/v1/info')).json();
    if (i.auth && (await fetch('/api/v1/state/system/name')).status === 401) return login();
  } catch { /* the connection's retries take over */ }
  connect();
})();
