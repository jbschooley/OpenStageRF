// Headless check of the rack UI (web/rack-ui) against a running control mock, through the
// rack's own API: unlock, a typed 1 kHz frequency, a mix to Deactivated, review and apply,
// undo, a Group / Ch pick and discard, the picker, a level, a name, meters, the matrix (unlink,
// one side each), relock, and no page errors; writes screenshots.  No npm packages: Node 22's
// fetch and WebSocket drive a Chromium headless shell over the DevTools protocol.
//   cargo control-mock -- --port 8093 --osc-port 0 --rack-sim      (the VisionCB rack's path)
//   cargo control-mock -- --port 8094 --osc-port 0                 (the full model, two radios)
//   node tools/control_mock/ui_check.js http://127.0.0.1:8093 [out_dir]
// Start each run on a fresh mock. The shell is looked up in ~/Library/Caches/ms-playwright
// (chromium_headless_shell-*), or CHROME=/path/to/chrome-headless-shell.
'use strict';
const { spawn } = require('child_process');
const fs = require('fs');
const base = process.env.HOME + '/Library/Caches/ms-playwright/';
const shell = fs.existsSync(base) ? fs.readdirSync(base).find((d) => d.startsWith('chromium_headless_shell')) : null;
const exe = process.env.CHROME || (shell && base + shell + '/chrome-headless-shell-mac-arm64/chrome-headless-shell');
const launch = async function (port = 9333) {
  const p = spawn(exe, [`--remote-debugging-port=${port}`, '--no-first-run', '--user-data-dir=' + require('os').tmpdir() + '/osrf-ui-check-' + port, '--window-size=1360,1000', 'about:blank'], { stdio: 'ignore' });
  for (let i = 0; i < 50; i++) {
    try { await fetch(`http://127.0.0.1:${port}/json/version`); break; } catch { await new Promise((r) => setTimeout(r, 100)); }
  }
  const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const pg = list.find((t) => t.type === 'page');
  const ws = new WebSocket(pg.webSocketDebuggerUrl);
  await new Promise((r) => (ws.onopen = r));
  let id = 0; const waiting = {}; const events = [];
  ws.onmessage = (e) => { const m = JSON.parse(e.data); if (m.id && waiting[m.id]) { waiting[m.id](m); delete waiting[m.id]; } else events.push(m); };
  const send = (method, params = {}) => new Promise((r) => { const i = ++id; waiting[i] = r; ws.send(JSON.stringify({ id: i, method, params })); });
  await send('Runtime.enable'); await send('Page.enable'); await send('Log.enable');
  await send('Emulation.setDeviceMetricsOverride', { width: 1360, height: 1000, deviceScaleFactor: 1, mobile: false });
  const evalJs = async (expr) => { const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true }); if (r.result.exceptionDetails) throw new Error(JSON.stringify(r.result.exceptionDetails)); return r.result.result.value; };
  return {
    send, eval: evalJs, events, proc: p,
    goto: async (url) => { await send('Page.navigate', { url }); await new Promise((r) => setTimeout(r, 1500)); },
    shot: async (path) => { const r = await send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: true }); fs.writeFileSync(path, Buffer.from(r.result.data, 'base64')); },
    errors: () => events.filter((e) => e.method === 'Runtime.exceptionThrown' || (e.method === 'Log.entryAdded' && e.params.entry.level === 'error') || (e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error')).map((e) => JSON.stringify(e.params).slice(0, 400)),
    close: () => { ws.close(); p.kill(); },
  };
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const B = process.argv[2] || 'http://127.0.0.1:8093';
const OUT = process.argv[3] || 'target/rack-ui-shots';
require('fs').mkdirSync(OUT, { recursive: true });
const get = (p) => fetch(B + '/api/v1/' + p).then((r) => r.json());
let fails = 0;
const ok = (c, m) => { console.log((c ? 'ok   ' : 'FAIL ') + m); if (!c) fails++; };
(async () => {
  const b = await launch(9333);
  try {
    const c0 = await get('state/carriers/0');
    await b.goto(B + '/#mixes');
    await sleep(1000);
    ok(await b.eval(`document.querySelectorAll('.box').length`) === (await get('state/features')).radios, 'one radio box per detected radio');
    ok(await b.eval(`document.querySelector('#lock').textContent`) === 'Locked', 'locked at boot');
    ok(await b.eval(`document.querySelector('#nav a[data-tab=scan]').hidden`) === !(await get('state/features')).scan, 'Scan tab follows /features/scan');
    await b.shot(OUT + '/01_mixes_locked.png');
    // unlock
    await b.eval(`document.querySelector('#lock').click()`); await sleep(200);
    await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent==='Unlock').click()`); await sleep(500);
    ok((await get('state/air/lock')) === false, 'unlocked through the dialog');
    // type a frequency (1 kHz)
    await b.eval(`document.querySelector('.freqval').click()`); await sleep(200);
    await b.eval(`(()=>{const i=document.querySelector('.freqin'); i.value='480.123'; i.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter'}));})()`); await sleep(600);
    ok((await get('state/air/carriers/0/freq_khz')) === 480123 && (await get('state/air/dirty')) === true, 'typed 480.123 staged');
    ok(await b.eval(`!document.querySelector('#bar').hidden && document.querySelector('#bar').textContent.includes('480.123')`), 'the changes bar shows it');
    // a below-floor frequency is refused at entry
    await b.eval(`document.querySelector('.freqval').click()`); await sleep(200);
    await b.eval(`(()=>{const i=document.querySelector('.freqin'); i.value='470.200'; i.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter'}));})()`); await sleep(300);
    ok((await b.eval(`document.querySelector('.freqtop .red') ? document.querySelector('.freqtop .red').textContent : ''`)).includes('470'), 'under-470 refused at entry');
    await b.eval(`document.activeElement.blur()`); await sleep(400);
    // mode list
    await b.eval(`document.querySelector('.modebtn').click()`); await sleep(200);
    const modes = await b.eval(`[...document.querySelectorAll('.modeitem .t')].map(x=>x.textContent)`);
    ok(modes.length >= 3, 'modes listed in order: ' + modes.join(', '));
    await b.shot(OUT + '/02_mode_list.png');
    await b.eval(`document.body.click()`); await sleep(200);
    // move mix 1 to Deactivated with the row menu
    const second = c0.mixes[1];
    await b.eval(`document.querySelector('.box').querySelectorAll('.mix')[1].querySelector('.handle').click()`); await sleep(200);
    await b.eval(`[...document.querySelectorAll('.menu button')].find(x=>x.textContent==='Deactivate').click()`); await sleep(600);
    ok((await get('state/air/carriers/0/inactive_mixes')).includes(second), `mix ${second} staged to Deactivated`);
    ok(await b.eval(`document.querySelector('.box').querySelectorAll('.mix').length`) === c0.mixes.length - 1 && await b.eval(`[...document.querySelectorAll('.parked .mix')].some(e=>+e.dataset.id===${second})`), 'the page shows it');
    await b.shot(OUT + '/03_staged.png');
    // review and apply
    await b.eval(`[...document.querySelectorAll('#bar button')].find(x=>x.textContent.startsWith('Review')).click()`); await sleep(300);
    await b.shot(OUT + '/04_review.png');
    await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent==='Apply').click()`); await sleep(2500);
    ok((await get('state/carriers/0/freq_khz')) === 480123, 'applied: radio on 480.123');
    ok(!(await get('state/carriers/0/mixes')).includes(second), 'applied: that mix is off air');
    ok((await get('state/air/dirty')) === false && (await get('state/air/undo')) === true, 'nothing staged, undo available');
    ok(await b.eval(`document.querySelector('#bar').hidden && !document.querySelector('#undo').disabled`), 'bar gone, Undo enabled');
    await b.shot(OUT + '/05_applied.png');
    // undo stages the old settings and shows the review
    await b.eval(`document.querySelector('#undo').click()`); await sleep(600);
    ok((await get('state/air/carriers/0/freq_khz')) === c0.freq_khz && await b.eval(`!document.querySelector('#dlg').hidden`), `undo staged ${c0.freq_khz} and opened the review`);
    await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent==='Apply').click()`); await sleep(2500);
    ok((await get('state/carriers/0/freq_khz')) === c0.freq_khz && JSON.stringify(await get('state/carriers/0/mixes')) === JSON.stringify(c0.mixes), 'undo applied');
    // Group / Ch: pick a channel of the first group
    const plan = await get('chanplan?carrier=0');
    if (plan.groups.length) {
      await b.eval(`(()=>{const s=document.querySelectorAll('.freqtop select')[1]; s.value=s.options[s.options.length-1].value; s.dispatchEvent(new Event('change'));})()`); await sleep(600);
      const a = await get('state/air/carriers/0');
      ok(a.group === plan.groups[0].name && a.channel != null, `channel pick staged: ${a.channel_label}`);
      await b.eval(`[...document.querySelectorAll('#bar button')].find(x=>x.textContent==='Discard').click()`); await sleep(500);
      ok((await get('state/air/dirty')) === false, 'discarded');
    }
    // picker dialog
    await b.eval(`[...document.querySelectorAll('.freqtop button')].find(x=>x.textContent==='All…').click()`); await sleep(600);
    ok(await b.eval(`document.querySelectorAll('#dlg .glist .g').length`) === plan.groups.length, 'picker lists the groups');
    await b.shot(OUT + '/06_picker.png');
    await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent==='Cancel').click()`); await sleep(200);
    // level (live)
    await b.eval(`(()=>{const r=document.querySelector('.box .mix input[type=range]'); r.value='-12'; r.dispatchEvent(new Event('change'));})()`); await sleep(800);
    ok((await get('state/mixes/0/master/gain_db')) === -12, 'level -12 dB applied');
    // name (live)
    await b.eval(`(()=>{const n=document.querySelector('.box .mix input.name'); n.value='Vox'; n.dispatchEvent(new Event('change'));})()`); await sleep(800);
    ok((await get('state/mixes/0/name')) === 'Vox', 'name applied');
    // meters move (input peaks)
    await sleep(500);
    ok(await b.eval(`[...document.querySelectorAll('[data-meter] .bar > i')].some(e=>parseFloat(e.style.width)>0)`), 'a mix meter shows level');
    // matrix: route mix 0 L to input 1 (unlinked) then link again
    await b.eval(`location.hash='#matrix'`); await sleep(500);
    await b.shot(OUT + '/07_matrix.png');
    await b.eval(`[...document.querySelectorAll('table.mx thead .linkbtn')][0].click()`); await sleep(600);
    ok((await get('state/mixes/0/linked')) === false, 'mix 0 unlinked');
    const cells = await b.eval(`[...document.querySelectorAll('table.mx tbody tr:not(.grp)')].length`);
    await b.eval(`document.querySelectorAll('table.mx tbody tr:not(.grp)')[1].querySelectorAll('button.cell')[0].click()`); await sleep(800);
    ok(JSON.stringify(await get('state/mixes/0/route')) === '[1,1]', `L of mix 0 to input 1 (${cells} rows): route ` + JSON.stringify(await get('state/mixes/0/route')));
    await b.eval(`document.querySelectorAll('table.mx tbody tr:not(.grp)')[0].querySelectorAll('button.cell')[1].click()`); await sleep(800);
    ok(JSON.stringify(await get('state/mixes/0/route')) === '[1,0]', 'R of mix 0 to input 0: route ' + JSON.stringify(await get('state/mixes/0/route')));
    // linked again: a click on the pair's second input in L takes the pair the right way round
    await b.eval(`[...document.querySelectorAll('table.mx thead .linkbtn')][0].click()`); await sleep(600);
    await b.eval(`document.querySelectorAll('table.mx tbody tr:not(.grp)')[0].querySelectorAll('button.cell')[0].click()`); await sleep(800);
    const pair = (await get('state/inputs/0/stereo')) === true;
    ok(JSON.stringify(await get('state/mixes/0/route')) === (pair ? '[0,1]' : '[0,0]'), `linked mix, ${pair ? 'linked' : 'unlinked'} pair: route ` + JSON.stringify(await get('state/mixes/0/route')));
    await b.shot(OUT + '/08_matrix_routed.png');
    await b.eval(`location.hash='#system'`); await sleep(400);
    await b.shot(OUT + '/09_system.png');
    // presets (when the rack keeps them): save, rename a mix, recall, apply: the name is back
    if ((await get('state/features')).presets) {
      await b.eval(`location.hash='#mixes'`); await sleep(400);
      const before = await get('state/mixes/0/name');
      await b.eval(`[...document.querySelectorAll('.modebar button')].find(x=>x.textContent==='Presets').click()`); await sleep(300);
      await b.eval(`(()=>{const i=document.querySelector('#dlg input[type=text]'); i.value='Band B';})()`);
      await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent.startsWith('Save current')).click()`); await sleep(1000);
      const list = await get('state/presets');
      ok(list.length === 1 && list[0].name === 'Band B', 'preset saved: ' + JSON.stringify(list));
      await b.shot(OUT + '/10_presets.png');
      await b.eval(`closeDlg()`);
      await b.eval(`(()=>{const n=document.querySelector('.box .mix input.name'); n.value='Other'; n.dispatchEvent(new Event('change'));})()`); await sleep(800);
      await b.eval(`[...document.querySelectorAll('.modebar button')].find(x=>x.textContent==='Presets').click()`); await sleep(300);
      await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent==='Recall…').click()`); await sleep(200);
      await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent==='Recall').click()`); await sleep(800);
      ok((await get('state/air/preset')) === list[0].id && await b.eval(`document.querySelector('#dlg h2').textContent`) === 'Apply to the air?', 'recall staged, review open');
      await b.eval(`[...document.querySelectorAll('#dlg button')].find(x=>x.textContent==='Apply').click()`); await sleep(2500);
      ok((await get('state/mixes/0/name')) === before && (await get('state/air/preset')) === null, `the preset's name is back (${before})`);
    }
    // relock
    await b.eval(`document.querySelector('#lock').click()`); await sleep(500);
    ok((await get('state/air/lock')) === true, 'locked again');
    const errs = b.errors();
    ok(errs.length === 0, 'no page errors' + (errs.length ? ': ' + errs.join('\n') : ''));
  } catch (e) { console.log('FAIL exception', e); fails++; }
  b.close();
  console.log(fails ? `${fails} failed` : 'all passed');
  process.exit(fails ? 1 : 0);
})();
