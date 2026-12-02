// Headless check of the rack UI's login (web/rack-ui, C10) against a control mock started with a
// password: the login page before anything else, a wrong password's message, the session after
// the right one, back to the login when the password changes, and Log out.  As ui_check.js:
// Node 22, a Chromium headless shell over the DevTools protocol, no npm packages.
//   cargo control-mock -- --port 8093 --osc-port 0 --rack-sim --password s3cret
//   node tools/control_mock/ui_auth_check.js http://127.0.0.1:8093 [out_dir]
// Start each run on a fresh mock.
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
fs.mkdirSync(OUT, { recursive: true });
let fails = 0;
const ok = (c, m) => { console.log((c ? 'ok   ' : 'FAIL ') + m); if (!c) fails++; };
const loginShown = (b) => b.eval(`!!document.querySelector('#main form input[type=password]')`);
const logIn = async (b, pw, ms = 1500) => {
  await b.eval(`(()=>{const i=document.querySelector('#main form input[type=password]'); i.value=${JSON.stringify(pw)}; i.dispatchEvent(new Event('input')); document.querySelector('#main form button').click();})()`);
  await sleep(ms);
};
(async () => {
  const b = await launch(9334);
  try {
    ok((await (await fetch(B + '/api/v1/info')).json()).auth === true, 'info says a password is set');
    await b.goto(B + '/#mixes');
    await sleep(500);
    ok(await loginShown(b), 'the login page first');
    ok(await b.eval(`document.querySelectorAll('.box').length`) === 0, 'nothing of the rack behind it');
    await b.shot(OUT + '/a1_login.png');
    await logIn(b, 'nope', 300);
    ok(await loginShown(b) && /wrong password/.test(await b.eval(`document.querySelector('#main form').textContent`)), 'a wrong password: its message, still the login');
    await logIn(b, 's3cret', 300);
    ok(/wait a second/.test(await b.eval(`document.querySelector('#main form').textContent`)), 'the lockout message right after it');
    await sleep(1100);
    await logIn(b, 's3cret');
    await sleep(1000);
    ok(!(await loginShown(b)) && await b.eval(`document.querySelectorAll('.box').length`) > 0, 'logged in: the rack page');
    ok(await b.eval(`document.cookie`) === '', 'the session cookie is HttpOnly (the page cannot read it)');
    ok(await b.eval(`fetch('/api/v1/state/system/name').then(r=>r.status)`) === 200, 'the browser reads the API with its session');
    await b.shot(OUT + '/a2_in.png');
    // a reload keeps the session
    await b.goto(B + '/#mixes');
    await sleep(1000);
    ok(!(await loginShown(b)) && await b.eval(`document.querySelectorAll('.box').length`) > 0, 'a reload stays logged in');
    // the password changed elsewhere: back to the login
    const r = await fetch(B + '/api/v1/config/auth', { method: 'PUT', body: JSON.stringify({ password: 'n3w-one', current: 's3cret' }) });
    ok(r.status === 200, 'password changed from another client');
    await sleep(3000);
    ok(await loginShown(b), 'the page went back to the login');
    await logIn(b, 'n3w-one');
    await sleep(1000);
    ok(!(await loginShown(b)), 'logged in with the new password');
    // Log out on the System page
    await b.goto(B + '/#system');
    await sleep(1500);
    await b.eval(`[...document.querySelectorAll('button')].find(x=>x.textContent==='Log out').click()`);
    await sleep(1500);
    ok(await loginShown(b), 'Log out: back to the login');
    ok(await b.eval(`fetch('/api/v1/state/system/name').then(r=>r.status)`) === 401, 'the session is gone');
    // only the expected refusals (401 on the probe and after the change) as errors
    const errs = b.errors().filter((e) => !/status of 401/.test(e) && !/config\/network/.test(e));
    ok(errs.length === 0, 'no other page errors' + (errs.length ? ': ' + errs.join('\n') : ''));
  } catch (e) { console.log('FAIL exception', e); fails++; }
  b.close();
  console.log(fails ? `${fails} failed` : 'all passed');
  process.exit(fails ? 1 : 0);
})();
