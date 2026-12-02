// OpenStageRF rack control UI (docs/control/API.md). No framework, no build step.
'use strict';

// ---------------------------------------------------------------- helpers
const $ = (s, r = document) => r.querySelector(s);
function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'style') el.style.cssText = v;
    else if (k in el && k !== 'list') el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of kids.flat()) if (c != null && c !== false) el.append(c.nodeType ? c : String(c));
  return el;
}
const fmtDb = (v) => (v <= -90 ? '-∞' : (v > 0 ? '+' : '') + v.toFixed(1));
const fmtMHz = (khz) => (khz / 1000).toFixed(3);
const hex = (n) => n.toString(16).padStart(6, '0');
let toastT = 0;
function toast(msg, info) {
  const t = $('#toast');
  t.textContent = msg;
  t.className = 'show' + (info ? ' info' : '');
  clearTimeout(toastT);
  toastT = setTimeout(() => (t.className = ''), 3500);
}

// Fader law, the same as core/control/src/fader.rs (API.md §2.3).
const LAW = [[0, -90], [0.0625, -60], [0.25, -30], [0.5, -10], [1, 10]];
function n2db(n) {
  n = Math.min(1, Math.max(0, n));
  for (let k = 1; k < LAW.length; k++) {
    const [n0, d0] = LAW[k - 1], [n1, d1] = LAW[k];
    if (n <= n1) return d0 + ((n - n0) * (d1 - d0)) / (n1 - n0);
  }
  return 10;
}
function db2n(db) {
  db = Math.min(10, Math.max(-90, db));
  for (let k = 1; k < LAW.length; k++) {
    const [n0, d0] = LAW[k - 1], [n1, d1] = LAW[k];
    if (db <= d1) return n0 + ((db - d0) * (n1 - n0)) / (d1 - d0);
  }
  return 1;
}

// ---------------------------------------------------------------- state store
let S = null; // the document of API.md §1
let rev = 0;
let myId = 0;
let loading = null;
const queued = [];
const binds = new Map(); // path -> Set(fn(value))

// Path segments name array elements by id (inputs, packs) or by position (everything else).
function locate(path) {
  const segs = path.split('/').filter(Boolean);
  let parent = null, key = null, node = S;
  for (const s of segs) {
    if (node == null || typeof node !== 'object') return null;
    parent = node;
    if (Array.isArray(node)) {
      const i = +s;
      const byPos = Number.isInteger(i) && node[i] && (node[i].id === undefined || String(node[i].id) === s) ? i : -1;
      key = byPos >= 0 ? byPos : node.findIndex((e) => e && String(e.id) === s);
      if (key < 0) return null;
    } else key = s;
    node = parent[key];
  }
  return { parent, key, value: node };
}
const get = (path) => { const l = S && locate(path); return l ? l.value : undefined; };
function put(path, value) {
  const l = locate(path);
  if (!l) return false;
  l.parent[l.key] = value;
  const fns = binds.get(path);
  if (fns) for (const f of fns) f(value);
  return true;
}
function bind(path, fn) {
  if (!binds.has(path)) binds.set(path, new Set());
  binds.get(path).add(fn);
  fn(get(path));
}

async function refetch() {
  if (loading) return loading;
  loading = (async () => {
    const r = await fetch('/api/v1/state');
    if (r.status === 401) { loading = null; return login(); }
    S = await r.json();
    rev = S.rev;
    $('#unit').textContent = S.system.name;
    const later = queued.splice(0).filter((m) => m.rev > rev);
    loading = null;
    render();
    for (const m of later) onChanged(m);
  })();
  return loading;
}

function onChanged(m) {
  if (loading) return queued.push(m);
  if (m.reload || m.rev !== rev + 1) return refetch();
  rev = m.rev;
  let missing = false;
  for (const [p, v] of Object.entries(m.changes)) if (!put(p, v)) missing = true;
  if (missing) refetch();
  if (m.changes['/system/name'] !== undefined) $('#unit').textContent = m.changes['/system/name'];
}

// ---------------------------------------------------------------- connection
let ws = null, reqId = 1, retry = 500;
const pending = new Map();
// The API password (C10): with one set the whole API needs it; the rack keeps this browser logged
// in with a session cookie (POST /api/v1/login), the page never keeps the password
let locked = false;
function login(msg) {
  if (locked) return;
  locked = true;
  if (ws) { ws.onclose = null; ws.close(); ws = null; }
  let v = '';
  const err = h('p', { class: 'muted' }, msg || '');
  const go = async (e) => {
    e.preventDefault();
    try {
      const r = await fetch('/api/v1/login', { method: 'POST', body: JSON.stringify({ password: v }) });
      if (r.ok) return location.reload();
      err.textContent = ((await r.json()).error || {}).message || 'refused';
    } catch { err.textContent = 'No answer from the rack'; }
  };
  $('#main').replaceChildren(h('form', { class: 'card', onsubmit: go }, h('h3', {}, 'Password'), h('p', {}, 'This rack needs its password.'),
    h('input', { type: 'password', autocomplete: 'current-password', oninput: (e) => (v = e.target.value) }), err, h('button', { type: 'submit' }, 'Log in')));
}
function connect() {
  if (locked) return;
  ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/api/v1/ws');
  ws.binaryType = 'arraybuffer';
  ws.onopen = () => { retry = 500; $('#conn').classList.add('on'); };
  ws.onclose = () => {
    $('#conn').classList.remove('on');
    for (const p of pending.values()) p.reject(new Error('disconnected'));
    pending.clear();
    setTimeout(connect, (retry = Math.min(retry * 2, 5000)));
  };
  ws.onmessage = (ev) => {
    if (typeof ev.data !== 'string') return onMeters(new DataView(ev.data));
    const m = JSON.parse(ev.data);
    switch (m.op) {
      case 'hello':
        myId = m.client;
        refetch().then(() => wantMeters());
        break;
      case 'changed': onChanged(m); break;
      case 'status': if (S) for (const [p, v] of Object.entries(m.changes)) put(p, v); break;
      case 'topology': refetch(); break;
      case 'result': {
        if (!m.ok && m.error.code === 'unauthorized') return login();
        const p = pending.get(m.id);
        if (!p) break;
        pending.delete(m.id);
        if (m.ok) p.resolve(m); else p.reject(Object.assign(new Error(m.error.message), m.error));
        break;
      }
    }
  };
}
function rpc(msg) {
  return new Promise((resolve, reject) => {
    if (!ws || ws.readyState !== 1) return reject(new Error('not connected'));
    msg.id = reqId++;
    pending.set(msg.id, { resolve, reject });
    ws.send(JSON.stringify(msg));
  });
}
const fail = (e) => toast(e.message || String(e));
function send(path, value, confirm) {
  return rpc({ op: 'set', path, value, confirm: !!confirm }).catch((e) => { fail(e); refetch(); throw e; });
}
function patch(changes, confirm) {
  return rpc({ op: 'patch', changes, confirm: !!confirm }).catch((e) => { fail(e); refetch(); throw e; });
}
function action(name, args, confirm) {
  return rpc({ op: 'action', name, args: args || {}, confirm: !!confirm });
}
// Fader moves: at most one set per path per 30 ms, and always the last value (API.md §3.2).
const throttle = new Map();
function sendThrottled(path, value) {
  let t = throttle.get(path);
  if (!t) throttle.set(path, (t = { last: 0, timer: 0, value }));
  t.value = value;
  const now = performance.now();
  const go = () => { t.last = performance.now(); t.timer = 0; send(path, t.value).catch(() => {}); };
  if (now - t.last >= 30) go();
  else if (!t.timer) t.timer = setTimeout(go, 30 - (now - t.last));
}
function wantMeters() {
  if (ws && ws.readyState === 1) rpc({ op: 'meters', rate_hz: document.hidden ? 0 : 30, format: 'binary' }).catch(() => {});
}
document.addEventListener('visibilitychange', wantMeters);

// ---------------------------------------------------------------- meters
const levIn = new Map(); // input id -> [peak, rms] codes
const levMix = new Map(); // mix id -> [[pk, rms], [pk, rms]?]
let meterEls = [];
function onMeters(dv) {
  if (!S || dv.getUint8(0) !== 0x4d) return;
  if (dv.getUint16(4, true) !== (S.topo & 0xffff)) return refetch();
  const nIn = dv.getUint8(6), nMix = dv.getUint8(7);
  // flags bit 0: RMS not measured (API.md §4): the bar shows the peak instead
  const lev = dv.getUint8(9) & 1 ? (k) => [dv.getUint8(k), dv.getUint8(k)] : (k) => [dv.getUint8(k), dv.getUint8(k + 1)];
  let k = 10;
  for (let j = 0; j < nIn && j < S.inputs.length; j++, k += 2) levIn.set(S.inputs[j].id, lev(k));
  k = 10 + 2 * nIn;
  const end = k + 2 * nMix; // a rack without mix meters sends none (n_mix 0)
  for (const m of S.mixes) {
    if (m.carrier == null) continue;
    const ch = m.width === 'stereo' ? 2 : 1, v = [];
    if (k + 2 * ch > end) break;
    for (let c = 0; c < ch; c++, k += 2) v.push(lev(k));
    levMix.set(m.id, v);
  }
}
// Code -> 0..1 on a -60..0 dBFS scale.
const pos = (code) => (code === 0 ? 0 : Math.max(0, Math.min(1, (code / 2 - 127.5 + 60) / 60)));
function meter(src, vertical, thin) {
  const mask = h('div', { class: 'mask' }), hold = h('div', { class: 'hold' });
  const el = h('div', { class: 'meter' + (vertical ? ' v' : '') + (thin ? ' thin' : '') }, mask, hold);
  meterEls.push({ el, mask, hold, src, vertical, held: 0, heldAt: 0, shown: -1 });
  return el;
}
function drawMeters(t) {
  for (const m of meterEls) {
    const v = m.src();
    const rms = v ? pos(v[1]) : 0, pk = v ? pos(v[0]) : 0;
    if (pk >= m.held || t - m.heldAt > 1500) { m.held = pk; m.heldAt = t; }
    if (Math.abs(rms - m.shown) > 0.004) {
      m.shown = rms;
      m.mask.style.transform = (m.vertical ? 'scaleY(' : 'scaleX(') + (1 - rms).toFixed(3) + ')';
    }
    const off = (m.held * 100).toFixed(1) + '%';
    if (m.vertical) m.hold.style.bottom = off; else m.hold.style.left = off;
    m.hold.style.background = v && v[0] >= 253 ? 'var(--bad)' : '#fff';
  }
  requestAnimationFrame(drawMeters);
}
requestAnimationFrame(drawMeters);

// ---------------------------------------------------------------- widgets
function fader(path, opts = {}) {
  const input = h('input', { type: 'range', min: 0, max: 1000, step: 1, 'aria-label': opts.label || path });
  const val = opts.valueEl;
  let dragging = false;
  const show = (db) => { if (val) val.textContent = fmtDb(db); };
  input.addEventListener('pointerdown', () => (dragging = true));
  window.addEventListener('pointerup', () => (dragging = false));
  input.addEventListener('input', () => {
    const db = Math.round(n2db(input.value / 1000) * 10) / 10;
    show(db);
    sendThrottled(path, db);
  });
  input.addEventListener('dblclick', () => { input.value = db2n(0) * 1000; show(0); send(path, 0); });
  bind(path, (db) => { if (db == null) return; show(db); if (!dragging) input.value = Math.round(db2n(db) * 1000); });
  return input;
}
function slider(path, min, max, step, fmt, cls) {
  const out = h('span', { class: 'num muted' });
  const input = h('input', { type: 'range', min, max, step, class: cls || '' });
  let dragging = false;
  input.addEventListener('pointerdown', () => (dragging = true));
  window.addEventListener('pointerup', () => (dragging = false));
  input.addEventListener('input', () => { out.textContent = fmt(+input.value); sendThrottled(path, +input.value); });
  input.addEventListener('dblclick', () => { input.value = 0; out.textContent = fmt(0); send(path, 0); });
  bind(path, (v) => { if (v == null) return; out.textContent = fmt(v); if (!dragging) input.value = v; });
  return [input, out];
}
function muteBtn(path, label = 'M') {
  const b = h('button', { class: 'mute', 'aria-pressed': 'false', text: label, onclick: () => send(path, !get(path)) });
  bind(path, (v) => { b.classList.toggle('on', !!v); b.setAttribute('aria-pressed', String(!!v)); });
  return b;
}
function toggleBtn(path, on, off, confirmMsg) {
  const b = h('button', { class: 'toggle', onclick: () => {
    const next = !get(path);
    if (confirmMsg && !confirm(confirmMsg)) return;
    send(path, next, !!confirmMsg);
  } });
  bind(path, (v) => { b.classList.toggle('on', !!v); b.textContent = v ? on : off; });
  return b;
}
function textField(path, label) {
  const input = h('input', { type: 'text', maxLength: 16, 'aria-label': label || path });
  input.addEventListener('change', () => send(path, input.value));
  bind(path, (v) => { if (document.activeElement !== input) input.value = v ?? ''; });
  return input;
}
function selectField(path, options, confirmMsg, fmt = (o) => o) {
  const sel = h('select', {}, options.map((o) => h('option', { value: String(o), text: fmt(o) })));
  sel.addEventListener('change', () => {
    let v = sel.value;
    if (typeof options[0] === 'number') v = +v;
    if (confirmMsg && !confirm(confirmMsg)) { sel.value = String(get(path)); return; }
    send(path, v, !!confirmMsg);
  });
  bind(path, (v) => (sel.value = String(v)));
  return sel;
}
function text(path, fmt = (v) => v) {
  const s = h('span');
  bind(path, (v) => (s.textContent = fmt(v)));
  return s;
}
function chip(path, fmt) {
  const c = h('span', { class: 'chip' });
  bind(path, (v) => { const [t, cls] = fmt(v); c.textContent = t; c.className = 'chip ' + (cls || ''); });
  return c;
}
function rssiBars(path) {
  const bars = h('span', { class: 'bars', title: 'RSSI' }, [4, 7, 10, 13].map((ht) => h('i', { style: `height:${ht}px` })));
  bind(path, (r) => {
    const best = r ? Math.max(...r.filter((x) => x != null), -200) : -200;
    const n = best >= -60 ? 4 : best >= -70 ? 3 : best >= -80 ? 2 : best >= -88 ? 1 : 0;
    [...bars.children].forEach((b, i) => b.classList.toggle('on', i < n));
    bars.title = r ? r.map((x) => (x == null ? '–' : x + ' dBm')).join(' / ') : 'no telemetry';
  });
  return bars;
}
const swatch = (m) => h('span', { class: 'swatch', style: `background:var(--m${m.color})` });
const inputLabel = (i) => {
  const partner = S.inputs.find((x) => x.id === i.id + 1);
  return i.stereo && partner ? `${i.name} + ${partner.name}` : i.name;
};
// Quick source: a convenience on top of the send matrix. The chosen input (or linked pair)
// goes to 0 dB, centred and unmuted; every other send of this mix goes off. One PATCH, one rev.
function setOnlySource(mixId, inputId) {
  const changes = {};
  for (const i of S.inputs) {
    const sb = `/mixes/${mixId}/sends/${i.id}`;
    const on = i.id === inputId;
    changes[sb + '/gain_db'] = on ? 0 : -90;
    if (on) { changes[sb + '/mute'] = false; changes[sb + '/pan'] = 0; }
  }
  return patch(changes);
}
function packsOf(mixId) { return S.packs.filter((p) => p.mix === mixId); }
const carrierLine = (c) => `${fmtMHz(c.freq_khz)} MHz · ${c.link_mode} · ${(c.latency_us / 1000).toFixed(1)} ms`;

// ---------------------------------------------------------------- channel plan (API.md §1.7, §2.5)
// Groups and channels come from the rack's host-generated tables; the operator picks, the rack
// never does. Warnings are advice: the rack transmits what was picked.
function noteText(n, short) {
  const other = n.carrier != null ? `carrier ${n.carrier + 1}` : '';
  switch (n.code) {
    case 'same_channel': return short ? `same as ${other}` : `Same channel as ${other}`;
    case 'incompatible': return short ? `${n.margin_khz} kHz vs ${other}` : `Fails the intermod check with ${other} (margin ${n.margin_khz} kHz)`;
    case 'unchecked': return short ? `unchecked vs ${other}` : `Not checked against ${other}: one of the two is not a table channel`;
    case 'other_table': return short ? `${other}: other plan` : `${other} uses another channel plan: not checked`;
    case 'not_in_table': return short ? 'not in table' : 'Entered by hand: not a channel of the table';
    case 'no_table': return short ? 'no plan' : 'No channel plan for this radio in its region';
    default: return n.code;
  }
}
const noteClass = (n) => (n.code === 'incompatible' || n.code === 'same_channel' ? 'bad' : 'warn');
function warnChips(path) {
  const box = h('div', { class: 'chips' });
  bind(path, (ws) => box.replaceChildren(...(ws || []).map((n) => h('span', { class: 'chip wrapchip ' + noteClass(n) }, '⚠ ' + noteText(n)))));
  return box;
}
function groupText(g) {
  const tv = g.tv_channels.length ? 'TV ' + g.tv_channels.join(', ') : '';
  const kind = g.kind === 'band' ? 'spread over the band' : g.kind === 'wide' ? 'across ' + tv : tv;
  return `${g.name} · ${kind} · ${g.channels.length} ch`;
}
// The carrier's groups and channels, each channel with the advice it would get against the other
// carriers now. Reloads when any carrier's frequency moves.
function channelPlan(cid, disabled) {
  const b = `/carriers/${cid}`;
  const box = h('div', { class: 'stack' }, h('span', { class: 'muted' }, 'Loading the channel plan…'));
  let shown = null, timer = 0, seq = 0;
  const load = async () => {
    const my = ++seq;
    let p;
    try { p = await (await fetch(`/api/v1/chanplan?carrier=${cid}`)).json(); } catch (e) { return; }
    if (my !== seq) return;
    if (!p.profile) { box.replaceChildren(h('span', { class: 'muted' }, 'No channel plan for this radio: enter a frequency by hand.')); return; }
    const pick = p.group ?? shown ?? p.groups[0].name;
    const gsel = h('select', { disabled }, p.groups.map((g) => h('option', { value: g.name, text: groupText(g), selected: g.name === pick })));
    const list = h('div', { class: 'chlist' });
    const draw = () => {
      shown = gsel.value;
      const g = p.groups.find((x) => x.name === gsel.value);
      list.replaceChildren(...g.channels.map((ch, i) => {
        const on = p.group === g.name && p.channel === i;
        const why = ch.notes.map((n) => noteText(n)).join('; ');
        return h('button', { class: 'rfch' + (on ? ' on' : ''), disabled, title: why || 'no warnings against the other carriers', onclick: () => {
          if (on) return;
          const msg = `Tune carrier ${cid + 1} to ${g.name} ch${i + 1}, ${fmtMHz(ch.khz)} MHz?` +
            (why ? `\n\nWarning: ${why}. Allowed: the rack transmits what you pick.` : '') +
            '\n\nIts packs lose audio until they follow.';
          if (confirm(msg)) patch({ [b + '/group']: g.name, [b + '/channel']: i }, true).catch(() => {});
        } }, h('b', {}, `ch${i + 1}`), h('span', { class: 'num' }, fmtMHz(ch.khz)),
          ch.notes.map((n) => h('span', { class: 'chip ' + noteClass(n) }, noteText(n, true))));
      }));
    };
    gsel.addEventListener('change', draw);
    draw();
    gsel.style.width = '100%';
    box.replaceChildren(
      h('label', { class: 'f' }, 'Group', gsel),
      h('span', { class: 'muted' }, `${p.region} · ${p.profile} · ${p.occupied_khz} kHz${p.provisional ? ' · provisional spectrum figures' : ''}`),
      list);
  };
  const reload = () => { clearTimeout(timer); timer = setTimeout(load, 30); };
  for (const c of S.carriers) bind(`/carriers/${c.id}/freq_khz`, reload);
  bind(b + '/channel_label', reload);
  return box;
}

// ---------------------------------------------------------------- views
function packChip(p) {
  const base = `/packs/${p.id}`;
  return h('span', { class: 'chip', title: `pack ${p.id}` },
    rssiBars(base + '/rssi_dbm'), text(base + '/name'),
    text(base + '/battery_pct', (b) => (b == null ? '' : b + '%')),
    text(base + '/online', (o) => (o ? '' : 'offline')));
}

function viewOverview(main) {
  const onAir = S.mixes.filter((m) => m.carrier != null);
  const idle = S.mixes.filter((m) => m.carrier == null);
  const status = h('div', { class: 'chips' },
    chip('/clock/state', (v) => ['clock ' + v, v === 'locked' ? 'ok' : 'warn']),
    S.slots.map((s) => chip(`/slots/${s.id}/present`, (p) => [`slot ${s.label}: ${p ? s.module.name : 'empty'}`, p ? '' : ''])),
    S.carriers.map((c) => chip(`/carriers/${c.id}/state`, (v) => [`carrier ${c.id + 1}: ${v.replace('_', ' ')}`, v === 'on_air' ? 'ok' : v === 'off' ? 'warn' : 'bad'])),
    S.carriers.map((c) => chip(`/carriers/${c.id}/warnings`, (ws) => [ws && ws.length ? `carrier ${c.id + 1}: ⚠ ${ws.map((n) => noteText(n, true)).join(', ')}` : '', ws && ws.length ? noteClass(ws[0]) : 'hidden'])),
    chip('/system/cpu_pct', (v) => ['CPU ' + v + '%', v > 85 ? 'warn' : '']));
  const card = (m) => {
    const car = m.carrier != null ? S.carriers[m.carrier] : null;
    const chans = m.width === 'mono' ? [0] : [0, 1];
    return h('div', { class: 'card mixcard', onclick: () => (location.hash = '#/mix/' + m.id) },
      h('div', { class: 'meters' }, chans.map((c) => meter(() => (levMix.get(m.id) || [])[c], true))),
      h('div', { class: 'stack' },
        h('div', { class: 'row' }, swatch(m), h('h2', { class: 'ttl sp' }, text(`/mixes/${m.id}/name`)),
          h('span', { onclick: (e) => e.stopPropagation() }, muteBtn(`/mixes/${m.id}/master/mute`))),
        h('div', { class: 'row' }, h('span', { class: 'db num' }, text(`/mixes/${m.id}/master/gain_db`, fmtDb)), h('span', { class: 'muted' }, 'dB')),
        h('div', { class: 'muted ttl' }, `Carrier ${m.carrier + 1} · ${m.width} · `, text(`/carriers/${m.carrier}/freq_khz`, (k) => fmtMHz(k) + ' MHz')),
        h('div', { class: 'chips' }, packsOf(m.id).map(packChip), packsOf(m.id).length ? null : h('span', { class: 'chip warn' }, 'no pack'))));
  };
  main.append(
    status,
    h('div', { class: 'grid section' }, onAir.map(card)),
    idle.length ? h('p', { class: 'muted section' }, `Not on air: ${idle.map((m) => m.name).join(', ')} (assign on the RF page).`) : null);
}

function viewMix(main, id, personal) {
  const m = S.mixes[id];
  if (!m) return main.append(h('p', {}, 'No such mix.'));
  const base = `/mixes/${id}`;
  const stereoMix = m.width !== 'mono';
  if (!personal) {
    main.append(h('div', { class: 'mixtabs' }, S.mixes.filter((x) => x.carrier != null || x.id === id).map((x) =>
      h('a', { href: '#/mix/' + x.id, class: x.id === id ? 'on' : '' }, x.name))));
  }
  const car = m.carrier != null ? S.carriers[m.carrier] : null;
  main.append(h('div', { class: 'mixhead' },
    swatch(m),
    h('h2', { class: 'ttl', title: 'Rename', style: 'cursor:pointer', onclick: () => {
      const n = prompt(`Mix name (what the packs show: 1-${S.limits.mix_name_len} characters: A-Z, a-z, 0-9, space and -)`, get(base + '/name'));
      if (n != null) send(base + '/name', n);
    } }, text(base + '/name')),
    car ? h('span', { class: 'chip' }, `Carrier ${m.carrier + 1} · ${carrierLine(car)}`) : h('span', { class: 'chip warn' }, 'not on air'),
    h('span', { class: 'chips' }, packsOf(id).map(packChip)),
    personal ? null : h('a', { class: 'chip', href: '#/my/' + id, title: 'Only this mix, no navigation: the link to give a band member' }, 'personal view')));

  const mVal = h('span', { class: 'val' });
  const masterMeters = h('div', { class: 'meters', style: 'position:absolute;left:0;right:0;bottom:6px;flex-direction:column;gap:2px' },
    (stereoMix ? [0, 1] : [0]).map((c) => meter(() => (levMix.get(id) || [])[c], false, true)));
  main.append(h('div', { class: 'card master chan', style: 'margin-bottom:12px' },
    h('div', { class: 'name' }, 'Master', h('small', {}, stereoMix ? 'stereo' : 'mono')),
    h('div', { class: 'fader' }, fader(base + '/master/gain_db', { valueEl: mVal, label: 'master' }), masterMeters),
    mVal, muteBtn(base + '/master/mute')));

  const quick = h('select', { 'aria-label': 'quick source' }, h('option', { value: '', text: 'Quick source…' }),
    S.inputs.filter((i) => !(i.id % 2 === 1 && S.inputs.some((x) => x.id === i.id - 1 && x.stereo)))
      .map((i) => h('option', { value: i.id, text: inputLabel(i) })));
  quick.addEventListener('change', () => {
    const v = quick.value;
    quick.value = '';
    if (v !== '' && confirm(`Set ${m.name} to ${inputLabel(S.inputs.find((i) => i.id === +v))} only? Every other send goes off.`)) setOnlySource(id, +v).catch(() => {});
  });
  main.append(h('div', { class: 'row', style: 'margin-bottom:8px' }, h('h3', { class: 'sp', style: 'margin:0' }, 'Sends'), quick));
  const list = h('div', { class: 'card', style: 'padding:0' });
  for (const inp of S.inputs) {
    const odd = inp.id % 2 === 1, pairedOdd = odd && S.inputs.some((x) => x.id === inp.id - 1 && x.stereo);
    if (pairedOdd) continue;
    const sb = `${base}/sends/${inp.id}`;
    const val = h('span', { class: 'val' });
    const ids = inp.stereo ? [inp.id, inp.id + 1] : [inp.id];
    const row = h('div', { class: 'chan' + (inp.active ? '' : ' dim') },
      h('div', { class: 'name', title: inputLabel(inp) }, inputLabel(inp), h('small', {}, `${S.slots[inp.slot].label}${inp.channel + 1}${inp.stereo ? '/' + (inp.channel + 2) : ''}${inp.active ? '' : ' · no signal'}`)),
      h('div', { class: 'fader' }, fader(sb + '/gain_db', { valueEl: val, label: inp.name }),
        h('div', { class: 'meters', style: 'position:absolute;left:0;right:0;bottom:6px;flex-direction:column;gap:2px' },
          ids.map((i) => meter(() => levIn.get(i), false, true)))),
      val, muteBtn(sb + '/mute'));
    if (stereoMix) {
      const [pan, out] = slider(sb + '/pan', -100, 100, 1, (v) => (v === 0 ? 'C' : v < 0 ? 'L' + -v : 'R' + v), 'pan');
      row.append(h('div', { class: 'panrow' }, h('span', {}, inp.stereo ? 'bal' : 'pan'), pan, out));
    }
    list.append(row);
  }
  main.append(list);
  if (!personal) {
    main.append(h('div', { class: 'row wrap section' },
      h('button', { onclick: () => {
        const from = prompt('Copy sends and master from mix number (1-' + S.mixes.length + ')');
        if (from) action('mix_copy', { from: +from - 1, to: id }).catch(fail);
      } }, 'Copy from…'),
      h('button', { class: 'danger', onclick: () => confirm(`Reset ${m.name}: every send off, master 0 dB?`) && action('mix_reset', { mix: id }).catch(fail) }, 'Reset mix')));
  }
}

function viewInputs(main) {
  const slots = h('div', { class: 'grid' }, S.slots.map((s) => {
    const md = s.module;
    return h('div', { class: 'card' + (md ? '' : ' off') },
      h('div', { class: 'row' }, h('h2', { class: 'sp' }, `Slot ${s.label}`), h('span', { class: 'chip' + (s.state === 'ok' ? ' ok' : ' warn') }, s.state)),
      md ? h('div', { class: 'stack', style: 'margin-top:8px' },
        h('div', {}, h('b', {}, md.name), h('span', { class: 'muted' }, ` · ${md.vendor} · rev ${md.hw_rev}`)),
        h('div', { class: 'chips' },
          h('span', { class: 'chip' }, `${md.channels_in} in / ${md.channels_out} out`),
          h('span', { class: 'chip' }, `${md.lanes_in} lane${md.lanes_in === 1 ? '' : 's'}`),
          s.lock == null ? null : chip(`/slots/${s.id}/lock`, (l) => [l ? 'locked' : 'no lock', l ? 'ok' : 'bad']),
          md.clock_master ? h('span', { class: 'chip' }, 'can be clock source') : null,
          h('span', { class: 'chip' }, `contract v${md.contract}`)),
        h('button', { onclick: () => action('identify', { slot: s.id }).then(() => toast('Identify sent', 1), fail) }, 'Identify'))
        : h('p', { class: 'muted' }, 'Empty'));
  }));
  const rows = S.inputs.map((inp) => {
    const b = `/inputs/${inp.id}`;
    const [trim, trimOut] = slider(b + '/trim_db', -12, 12, 0.1, (v) => (v > 0 ? '+' : '') + v.toFixed(1) + ' dB');
    let gain = h('span', { class: 'muted' }, '—');
    if (inp.gain_range) {
      const [g, gOut] = slider(b + '/gain_db', inp.gain_range[0], inp.gain_range[1], 0.5, (v) => v.toFixed(1) + ' dB');
      gain = h('div', { class: 'row' }, g, gOut);
    }
    return h('tr', {},
      h('td', { class: 'num muted' }, `${S.slots[inp.slot].label}${inp.channel + 1}`),
      h('td', { style: 'min-width:120px' }, textField(b + '/name', 'name'), meter(() => levIn.get(inp.id), false, true)),
      h('td', { style: 'min-width:180px' }, h('div', { class: 'row' }, trim, trimOut)),
      h('td', { style: 'min-width:180px' }, gain),
      h('td', {}, inp.id % 2 === 0 && S.inputs.some((x) => x.id === inp.id + 1) ? toggleBtn(b + '/stereo', 'Stereo', 'Mono') : null),
      h('td', {}, chip(b + '/active', (a) => [a ? 'ok' : 'no signal', a ? 'ok' : 'bad'])));
  });
  main.append(slots, h('div', { class: 'card section' }, h('h3', {}, 'Input channels'),
    h('div', { class: 'tablewrap' }, h('table', {},
      h('thead', {}, h('tr', {}, ['Ch', 'Name', 'Trim', 'Analog gain', 'Link', 'State'].map((t) => h('th', {}, t)))),
      h('tbody', {}, rows))),
    h('p', { class: 'muted' }, 'Trim is the digital ±12 dB in the router; analog gain is the module ADC. Meters read after trim. Linking pairs an odd/even channel: one send drives both and pan becomes balance.')));
}

function viewRF(main) {
  const cards = S.carriers.map((c) => {
    const b = `/carriers/${c.id}`;
    const r = c.radio;
    const disabled = !r;
    const freq = h('input', { type: 'number', step: 0.025, min: r ? r.band_khz[0] / 1000 : 470, max: r ? r.band_khz[1] / 1000 : 608, disabled });
    bind(b + '/freq_khz', (k) => { if (document.activeElement !== freq) freq.value = fmtMHz(k); });
    const applyFreq = h('button', { disabled, onclick: () => {
      const khz = Math.round(parseFloat(freq.value) * 1000);
      if (confirm(`Retune carrier ${c.id + 1} to ${fmtMHz(khz)} MHz by hand? A frequency outside the channel plan is not checked against the other carrier. Its packs lose audio until they follow.`)) send(b + '/freq_khz', khz, true).catch(() => {});
    } }, 'Set');
    const layout = h('div', { class: 'stack' });
    const lay = [...c.layout], mx = [...c.mixes]; // edited locally until Apply
    const drawLayout = () => {
      layout.replaceChildren(...lay.map((w, pos) => h('div', { class: 'row' },
        h('span', { class: 'muted', style: 'width:72px' }, `Position ${pos + 1}`),
        h('select', { 'data-pos': pos, 'data-k': 'w', disabled }, ['stereo', 'mono'].map((o) => h('option', { value: o, text: o, selected: o === w }))),
        h('select', { 'data-pos': pos, 'data-k': 'm', class: 'sp', disabled }, [h('option', { value: '', text: '— none —' }),
          ...S.mixes.map((m) => h('option', { value: m.id, text: m.name, selected: mx[pos] === m.id }))]))));
    };
    drawLayout();
    const maxPos = r ? Math.min(S.limits.mixes_per_carrier, 2 * r.max_stereo) : 2;
    const editLayout = h('div', { class: 'row wrap' },
      h('button', { disabled, onclick: () => { if (lay.length < maxPos) { lay.push('mono'); mx.push(null); drawLayout(); } } }, '+ position'),
      h('button', { disabled, onclick: () => { if (lay.length > 1) { lay.pop(); mx.pop(); drawLayout(); } } }, '− position'),
      h('button', { class: 'primary', disabled, onclick: () => {
        const lay = [...layout.querySelectorAll('select[data-k=w]')].map((s) => s.value);
        const mixes = [...layout.querySelectorAll('select[data-k=m]')].map((s) => (s.value === '' ? null : +s.value));
        if (confirm(`Apply this layout to carrier ${c.id + 1}? Audio on it restarts.`)) patch({ [b + '/layout']: lay, [b + '/mixes']: mixes }, true).catch(() => {});
      } }, 'Apply layout'));
    return h('div', { class: 'card stack' + (r ? '' : ' off') },
      h('div', { class: 'row' }, h('h2', { class: 'sp' }, `Carrier ${c.id + 1}`),
        chip(b + '/state', (v) => [v.replace('_', ' '), v === 'on_air' ? 'ok' : v === 'off' ? 'warn' : 'bad']),
        toggleBtn(b + '/rf_on', 'RF on', 'RF off')),
      h('div', { class: 'muted' }, r ? `${r.type} · ${r.band_khz[0] / 1000}–${r.band_khz[1] / 1000} MHz · up to ${r.max_stereo} stereo${r.experimental ? ' (experimental)' : ''}` : 'No radio in this slot'),
      h('h3', { class: 'section' }, 'Channel'),
      h('div', { class: 'row' }, h('span', { class: 'big num' }, text(b + '/freq_khz', (k) => fmtMHz(k) + ' MHz')),
        text(b + '/channel_label', (l) => (l ? `· ${l}` : '· entered by hand'))),
      warnChips(b + '/warnings'),
      r ? channelPlan(c.id, disabled) : null,
      h('label', { class: 'f' }, 'Or a frequency by hand (MHz)', h('div', { class: 'row' }, freq, applyFreq)),
      h('p', { class: 'muted' }, 'Warnings are advice from the precomputed tables: the same channel on both radios, or channels that fail the intermod check, are allowed. Nothing transmits below 470.000 MHz, carrier edges included.'),
      h('div', { class: 'row' },
        h('label', { class: 'f sp' }, 'Link mode', selectField(b + '/link_mode', S.limits.link_modes, 'Change the link mode? Audio on this carrier restarts.')),
        h('label', { class: 'f sp' }, 'RF power', selectField(b + '/tx_power_mw', [1, 10, 25, 50, 100], null, (v) => v + ' mW'))),
      h('div', { class: 'chips' },
        text(b + '/latency_us', (u) => `design latency ${(u / 1000).toFixed(1)} ms (unverified)`),
        chip(b + '/wmas_ok', (v) => [v ? 'WMAS ≥3 ch/MHz' : 'below WMAS floor', v ? 'ok' : 'bad']),
        h('span', { class: 'chip' }, `${c.bandwidth_khz} kHz`)),
      h('h3', { class: 'section' }, 'Mixes on this carrier'), layout, editLayout);
  });
  const packRows = S.packs.map((p) => {
    const b = `/packs/${p.id}`;
    return h('tr', {},
      h('td', {}, textField(b + '/name', 'pack name')),
      h('td', {}, selectField(b + '/mix', S.mixes.map((m) => m.id), null, (i) => S.mixes[i].name)),
      h('td', {}, selectField(b + '/listen', ['stereo', 'left', 'right', 'sum'])),
      h('td', {}, rssiBars(b + '/rssi_dbm'), ' ', text(b + '/rssi_dbm', (r) => (r ? r.map((x) => x ?? '–').join(' / ') : '–'))),
      h('td', { class: 'num' }, text(b + '/battery_pct', (v) => (v == null ? '–' : v + '%'))),
      h('td', {}, chip(b + '/online', (o) => [o ? 'online' : 'offline', o ? 'ok' : 'bad'])),
      h('td', {}, h('button', { onclick: () => action('identify', { pack: p.id }).then(() => toast('Identify sent', 1), fail) }, 'ID'),
        ' ', h('button', { class: 'danger', onclick: () => confirm(`Forget ${p.name}?`) && action('forget_pack', { id: p.id }).catch(fail) }, '✕')));
  });
  const pairSel = h('select', {}, S.mixes.filter((m) => m.carrier != null).map((m) => h('option', { value: m.id, text: m.name })));
  main.append(h('div', { class: 'grid wide' }, cards),
    h('div', { class: 'card section' },
      h('div', { class: 'row wrap' }, h('h2', { class: 'sp' }, 'Packs'), pairSel,
        h('button', { class: 'primary', onclick: () => action('pair', { mix: +pairSel.value, seconds: 60 }).then(() => toast('Pairing open for 60 s: hold the pack’s pair button', 1), fail) }, 'Pair a pack')),
      h('div', { class: 'tablewrap' }, h('table', {},
        h('thead', {}, h('tr', {}, ['Name', 'Mix', 'Listen', 'RSSI (dBm)', 'Battery', 'Link', ''].map((t) => h('th', {}, t)))),
        h('tbody', {}, packRows))),
      h('p', { class: 'muted' }, 'Pack telemetry needs the uplink return slot, which the receive-only pack does not have yet: the mock simulates it.')));
}

function viewClock(main) {
  const opts = ['internal', ...S.slots.map((s) => 'slot' + s.id)];
  const usable = (o) => o === 'internal' || (() => { const m = S.slots[+o.slice(4)].module; return m && (m.clock_master || m.has_clk_rec); })();
  const sel = h('select', {}, opts.map((o) => h('option', { value: o, disabled: !usable(o),
    text: o === 'internal' ? 'Internal (radio reference)' : `Slot ${S.slots[+o.slice(4)].label}: ${S.slots[+o.slice(4)].module ? S.slots[+o.slice(4)].module.name : 'empty'}` })));
  bind('/clock/source', (v) => (sel.value = v));
  sel.addEventListener('change', () => {
    if (confirm('Change the clock source? Audio restarts while the clock relocks.')) send('/clock/source', sel.value, true).catch(() => {});
    else sel.value = get('/clock/source');
  });
  main.append(h('div', { class: 'grid' },
    h('div', { class: 'card stack' }, h('h2', {}, 'Clock source'),
      h('label', { class: 'f' }, 'Source', sel),
      h('label', { class: 'f' }, 'Lock reference', selectField('/clock/reference', ['auto', 'clk_rec', 'fclk'], 'Change the lock reference? Audio restarts while the clock relocks.')),
      h('div', { class: 'chips' },
        chip('/clock/state', (v) => [v, v === 'locked' ? 'ok' : v === 'acquiring' ? 'warn' : 'bad']),
        h('span', { class: 'chip' }, `${S.clock.sample_rate / 1000} kHz`),
        chip('/clock/trim_ppm', (v) => [`radio trim ${v >= 0 ? '+' : ''}${v.toFixed(2)} ppm`, ''])),
      h('p', { class: 'muted' }, 'Internal: the audio clock follows the radio. A slot: the console clock drives the audio and the radio symbol rate is trimmed to follow it (plan D61); the carrier frequency never moves.')),
    h('div', { class: 'card stack' }, h('h2', {}, 'Clock seen per slot'),
      S.slots.map((s) => h('div', { class: 'row' }, h('span', { class: 'sp' }, `Slot ${s.label}`),
        text(`/clock/slot_hz`, (hz) => (hz[s.id] == null ? 'no clock' : (hz[s.id] / 1e6).toFixed(4) + ' MHz')),
        s.lock == null ? null : chip(`/slots/${s.id}/lock`, (l) => [l ? 'locked' : 'unlocked', l ? 'ok' : 'bad']))))));
}

function viewSystem(main) {
  const sys = S.system;
  const net = sys.network;
  const ip = h('input', { type: 'text', value: net.ip }), mask = h('input', { type: 'text', value: net.netmask }), gw = h('input', { type: 'text', value: net.gateway });
  const dhcp = h('select', {}, h('option', { value: 'true', text: 'DHCP', selected: net.dhcp }), h('option', { value: 'false', text: 'Static', selected: !net.dhcp }));
  const fw = h('input', { type: 'file' });
  const scenes = h('div', { class: 'stack' });
  const drawScenes = () => scenes.replaceChildren(...(S.scenes.length ? S.scenes.map((sc) => h('div', { class: 'row' },
    h('span', { class: 'sp ttl' }, `${sc.id + 1}. ${sc.name}`),
    h('button', { class: 'primary', onclick: () => action('scene_recall', { id: sc.id }).then(() => toast('Recalled ' + sc.name, 1), fail) }, 'Recall'),
    h('button', { onclick: () => confirm(`Overwrite ${sc.name} with the current mixes?`) && action('scene_store', { id: sc.id, name: sc.name }).catch(fail) }, 'Store'),
    h('button', { class: 'danger', onclick: () => confirm(`Delete ${sc.name}?`) && action('scene_delete', { id: sc.id }).catch(fail) }, '✕'))) : [h('p', { class: 'muted' }, 'No scenes stored.')]));
  drawScenes();
  main.append(h('div', { class: 'grid' },
    h('div', { class: 'card stack' }, h('h2', {}, 'Unit'),
      h('label', { class: 'f' }, 'Name', textField('/system/name', 'unit name')),
      // the system RF switch: at once, with confirm (off: no carrier transmits; each keeps its own)
      h('div', { class: 'row' }, h('span', { class: 'muted sp' }, 'System RF switch (every radio)'),
        toggleBtn('/system/rf_on', 'RF on', 'RF OFF', 'Switch RF for every radio now? Off: packs lose audio.')),
      h('div', { class: 'chips' }, h('span', { class: 'chip' }, sys.model), h('span', { class: 'chip' }, 'serial ' + sys.serial),
        chip('/system/uptime_s', (s) => [`up ${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`, '']),
        chip('/system/cpu_pct', (v) => [`CPU ${v}%`, v > 85 ? 'warn' : '']),
        chip('/system/temp_c', (v) => [`${v.toFixed(1)} °C`, v > 80 ? 'warn' : ''])),
      h('div', { class: 'row' }, h('span', { class: 'muted sp' }, 'Rack key ', text('/system/key_fp')),
        h('button', { onclick: () => confirm('New key for the rack (both carriers)? Every pack must be paired again.') && action('rekey', {}, true).catch(fail) }, 'Rekey'))),
    h('div', { class: 'card stack' }, h('h2', {}, 'Network'),
      h('div', { class: 'chips' }, chip('/system/network/link', (l) => ['link ' + l, l === 'down' ? 'bad' : 'ok']),
        h('span', { class: 'chip' }, 'MAC ' + net.mac), chip('/system/network/ip_now', (v) => ['now ' + v, ''])),
      h('label', { class: 'f' }, 'Mode', dhcp),
      h('div', { class: 'row' }, h('label', { class: 'f sp' }, 'Address', ip), h('label', { class: 'f sp' }, 'Netmask', mask)),
      h('label', { class: 'f' }, 'Gateway', gw),
      h('button', { onclick: () => confirm('Apply network settings? This page may lose the connection.') &&
        patch({ '/system/network/dhcp': dhcp.value === 'true', '/system/network/ip': ip.value, '/system/network/netmask': mask.value, '/system/network/gateway': gw.value }, true).catch(() => {}) }, 'Apply network')),
    h('div', { class: 'card stack' }, h('h2', {}, 'OSC'),
      h('div', { class: 'row' }, h('span', { class: 'sp' }, 'OSC control'), toggleBtn('/system/osc/enabled', 'On', 'Off')),
      h('div', { class: 'row' }, h('span', { class: 'sp' }, 'Writes over OSC'), toggleBtn('/system/osc/write', 'Allowed', 'Read only')),
      h('label', { class: 'f' }, 'UDP port', (() => { const i = h('input', { type: 'number', min: 1024, max: 65535 });
        bind('/system/osc/port', (v) => (i.value = v)); i.addEventListener('change', () => send('/system/osc/port', +i.value).catch(() => {})); return i; })()),
      h('p', { class: 'muted' }, 'Addresses mirror the API paths under /osrf, e.g. /osrf/mixes/0/master/gain_db; /osrf/n/... takes 0..1 fader values.')),
    h('div', { class: 'card stack' }, h('h2', {}, 'Scenes'), scenes,
      h('button', { onclick: () => {
        const free = [...Array(S.limits.scenes).keys()].find((k) => !S.scenes.some((s) => s.id === k));
        if (free == null) return toast('Scene store full');
        const n = prompt('Scene name', 'Scene ' + (free + 1));
        if (n) action('scene_store', { id: free, name: n }).catch(fail);
      } }, 'Store current as new scene'),
      h('p', { class: 'muted' }, 'Scenes hold mixes and input names/trims, never RF, clock or network.')),
    h('div', { class: 'card stack' }, h('h2', {}, 'Firmware'),
      h('div', { class: 'chips' }, h('span', { class: 'chip' }, 'running ' + sys.firmware.version),
        chip('/system/firmware/update', (u) => [u, u === 'failed' ? 'bad' : u === 'idle' ? '' : 'warn']),
        sys.firmware.staged_version ? h('span', { class: 'chip warn' }, 'staged ' + sys.firmware.staged_version) : null),
      fw,
      h('div', { class: 'row wrap' },
        h('button', { onclick: async () => {
          if (!fw.files[0]) return toast('Choose a bundle first');
          const r = await fetch('/api/v1/firmware', { method: 'POST', body: fw.files[0] });
          const j = await r.json();
          if (r.ok) toast('Staged ' + j.staged_version, 1); else toast(j.error.message);
        } }, 'Upload'),
        h('button', { class: 'danger', disabled: sys.firmware.update !== 'staged', onclick: () =>
          confirm('Apply the staged firmware? AUDIO STOPS on every carrier until the update finishes.') && action('firmware_apply', {}, true).catch(fail) }, 'Apply update'))),
    h('div', { class: 'card stack' }, h('h2', {}, 'Configuration'),
      h('div', { class: 'row wrap' },
        h('a', { href: '/api/v1/config', download: 'rack-config.json' }, h('button', {}, 'Export')),
        h('button', { onclick: () => {
          const f = h('input', { type: 'file', accept: '.json,application/json' });
          f.onchange = async () => {
            const body = await f.files[0].text();
            if (!confirm('Import this configuration? Audio restarts.')) return;
            const r = await fetch('/api/v1/config?confirm=1', { method: 'PUT', body });
            if (!r.ok) toast((await r.json()).error.message); else toast('Imported', 1);
          };
          f.click();
        } }, 'Import…'),
        h('button', { class: 'danger', onclick: () => confirm('Reboot the rack? Audio stops.') && action('reboot', {}, true).then(() => toast('Rebooting', 1), fail) }, 'Reboot')))));
}

// ---------------------------------------------------------------- router
function render() {
  if (!S || locked) return;
  binds.clear();
  meterEls = [];
  const main = $('#main');
  main.replaceChildren();
  const [, page, arg] = (location.hash || '#/').split('/');
  const personal = page === 'my';
  document.body.classList.toggle('personal', personal);
  for (const a of document.querySelectorAll('#nav a')) {
    const target = a.getAttribute('href').split('/')[1];
    a.classList.toggle('on', a.dataset.match ? page === a.dataset.match : target === (page || ''));
  }
  switch (page) {
    case 'mix': case 'my': viewMix(main, +arg || 0, personal); break;
    case 'inputs': viewInputs(main); break;
    case 'rf': viewRF(main); break;
    case 'clock': viewClock(main); break;
    case 'system': viewSystem(main); break;
    default: viewOverview(main);
  }
}
window.addEventListener('hashchange', render);
// with a password set (info.auth) and no session: the login first
fetch('/api/v1/info').then((r) => r.json()).then(async (i) => {
  if (i.auth && (await fetch('/api/v1/state/system/name')).status === 401) return login();
  connect();
}, connect);
