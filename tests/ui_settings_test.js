'use strict';
// VeyraSub 0.5.0 settings page tests: run the real inline script in jsdom against a local stub
// of the settings HTTP contract. No real exe, no network beyond 127.0.0.1.
//
//   node tests/ui_settings_test.js
//
// jsdom is resolved from the normal module path first, then from .cache/ui-check/node_modules.

const fs = require('fs');
const path = require('path');
const http = require('http');

let JSDOM, VirtualConsole;
try {
  ({ JSDOM, VirtualConsole } = require('jsdom'));
} catch (first) {
  try {
    ({ JSDOM, VirtualConsole } = require(path.join(__dirname, '..', '.cache', 'ui-check', 'node_modules', 'jsdom')));
  } catch (second) {
    console.error('jsdom not found. Install it under .cache/ui-check (npm install --prefix .cache/ui-check jsdom).');
    console.error(String(second && second.message || second));
    process.exit(2);
  }
}

const HTML_PATH = path.resolve(__dirname, '..', 'assets', 'settings.html');
const HTML = fs.readFileSync(HTML_PATH, 'utf8');
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

let passed = 0;
let failed = 0;
const failures = [];
function check(name, cond, detail) {
  if (cond) {
    passed++;
    console.log('  ok   ' + name);
  } else {
    failed++;
    failures.push(name + (detail ? ' :: ' + detail : ''));
    console.log('  FAIL ' + name + (detail ? ' :: ' + detail : ''));
  }
}
function same(name, actual, expected) {
  check(name, actual === expected, 'actual=' + JSON.stringify(actual) + ' expected=' + JSON.stringify(expected));
}
function deep(name, actual, expected) {
  check(name, JSON.stringify(actual) === JSON.stringify(expected),
    'actual=' + JSON.stringify(actual) + ' expected=' + JSON.stringify(expected));
}
function includes(name, haystack, needle) {
  check(name, typeof haystack === 'string' && haystack.includes(needle), 'text=' + JSON.stringify(haystack));
}
function pct(name, actual, expected) {
  const v = parseFloat(actual);
  check(name, typeof actual === 'string' && actual.endsWith('%') && Math.abs(v - expected) <= 0.00011,
    'actual=' + JSON.stringify(actual) + ' expected≈' + expected + '%');
}
async function waitTrue(fn, timeout, interval) {
  const end = Date.now() + (timeout || 4000);
  while (Date.now() < end) {
    try { if (fn()) return true; } catch (_) {}
    await sleep(interval || 25);
  }
  try { return !!fn(); } catch (_) { return false; }
}
function clone(value) { return JSON.parse(JSON.stringify(value)); }
function sortedKeys(obj) { return Object.keys(obj || {}).sort(); }

const DEFAULT_REGIONS = {
  talk: { x: 48, y: 500, width: 1270, height: 200, font_size: 32, color: '#FFFFFF', linger_ms: 1000, lyric_lines: 3 },
  music: { x: 48, y: 24, width: 1270, height: 300, font_size: 36, color: '#FFE4A3', linger_ms: 1000, lyric_lines: 3 },
  npc: { x: 48, y: 340, width: 820, height: 145, font_size: 30, color: '#DDF4FF', linger_ms: 1000, lyric_lines: 3 },
  police: { x: 888, y: 340, width: 430, height: 145, font_size: 30, color: '#FFE4D6', linger_ms: 1000, lyric_lines: 3 }
};
const DEFAULT_KINDS = ['radio', 'music', 'npc', 'police'];
const REGION_KEYS = ['talk', 'music', 'npc', 'police'];

function freshState() {
  return {
    version: '0.5.0',
    config: {
      opacity: 0.94, mode: 'bilingual', delay_ms: 0, visible: true,
      enabled_kinds: clone(DEFAULT_KINDS),
      regions: clone(DEFAULT_REGIONS)
    },
    status: {
      worker: '运行中', worker_detail: 'Veyra worker 已连接', capture: '采集中',
      device: '扬声器 (Realtek(R) Audio)', audio_format: '48000 Hz · 2 ch · float32',
      resources_loaded: 4, resources_total: 4, resources_issues: [],
      caption_active: true, source_kind: 'radio', translation_available: true,
      packets_sent: 128, last_error: null
    },
    work_area: { width: 1920, height: 1080 },
    font: 'Noto Sans SC · 内置字体',
    hotkeys: [
      { action: '退出字幕', keys: 'Ctrl+Alt+Q' },
      { action: '显示 / 隐藏字幕', keys: 'Ctrl+Alt+H' },
      { action: '打开本设置页', keys: 'Ctrl+Alt+O' }
    ],
    settings_url: 'http://127.0.0.1/'
  };
}

async function startServer() {
  const srv = {
    state: freshState(),
    requests: [],
    actions: [],
    failConfig: false,
    stateFail: false,
    quit: false
  };
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (chunk) => { body += chunk; });
    req.on('end', () => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const send = (code, obj) => {
        res.writeHead(code, { 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store' });
        res.end(JSON.stringify(obj));
      };
      if (req.method === 'GET' && url.pathname === '/api/state') {
        srv.requests.push({ method: 'GET', path: '/api/state' });
        if (srv.stateFail || srv.quit) { res.writeHead(503); res.end('offline'); return; }
        send(200, srv.state);
        return;
      }
      if (req.method === 'POST' && url.pathname === '/api/config') {
        let parsed = null;
        try { parsed = JSON.parse(body); } catch (_) { parsed = null; }
        srv.requests.push({ method: 'POST', path: '/api/config', body: parsed });
        if (srv.failConfig) { send(500, { ok: false, error: '模拟保存失败' }); return; }
        if (!parsed) { send(400, { ok: false, error: '配置无效' }); return; }
        srv.state.config = parsed;
        send(200, { ok: true, config: parsed });
        return;
      }
      if (req.method === 'POST' && url.pathname === '/api/action') {
        let parsed = null;
        try { parsed = JSON.parse(body); } catch (_) { parsed = null; }
        srv.actions.push(parsed);
        if (parsed && parsed.action === 'quit') srv.quit = true;
        send(200, { ok: true });
        return;
      }
      if (req.method === 'GET' && (url.pathname === '/' || url.pathname === '/settings')) {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(HTML);
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  srv.port = server.address().port;
  srv.base = 'http://127.0.0.1:' + srv.port + '/';
  srv.close = () => new Promise((resolve) => server.close(resolve));
  srv.posts = () => srv.requests.filter((r) => r.method === 'POST' && r.path === '/api/config').map((r) => r.body);
  srv.lastPost = () => { const p = srv.posts(); return p[p.length - 1]; };
  srv.reset = (overrides) => {
    srv.state = freshState();
    if (overrides) {
      for (const key of Object.keys(overrides)) srv.state[key] = overrides[key];
    }
    srv.requests.length = 0;
    srv.actions.length = 0;
    srv.failConfig = false;
    srv.stateFail = false;
    srv.quit = false;
  };
  return srv;
}

function polyfillDialog(win) {
  const proto = win.HTMLDialogElement && win.HTMLDialogElement.prototype;
  if (!proto) return;
  if (typeof proto.showModal !== 'function') {
    proto.showModal = function () { this.setAttribute('open', ''); };
  }
  if (typeof proto.close !== 'function') {
    proto.close = function (value) {
      if (value !== undefined) this.returnValue = String(value);
      this.removeAttribute('open');
      this.dispatchEvent(new win.Event('close'));
    };
  }
}

function openPage(srv) {
  const errors = [];
  const virtualConsole = new VirtualConsole();
  virtualConsole.on('jsdomError', (err) => errors.push(String(err && err.message || err)));
  virtualConsole.on('error', (...args) => errors.push('console.error: ' + args.map(String).join(' ')));
  const dom = new JSDOM(HTML, {
    url: srv.base,
    runScripts: 'dangerously',
    pretendToBeVisual: true,
    virtualConsole,
    beforeParse(window) {
      window.fetch = (input, init) => {
        const target = (typeof input === 'string') ? new URL(input, srv.base).toString() : input;
        return globalThis.fetch(target, init);
      };
      Object.defineProperty(window, 'AbortController', { value: globalThis.AbortController, writable: true, configurable: true });
      window.confirm = () => true;
    }
  });
  polyfillDialog(dom.window);
  const win = dom.window;
  const doc = win.document;
  const $ = (id) => doc.getElementById(id);
  const qsa = (sel) => Array.from(doc.querySelectorAll(sel));
  const input = (el, value) => { el.value = String(value); el.dispatchEvent(new win.Event('input', { bubbles: true })); };
  const change = (el) => el.dispatchEvent(new win.Event('change', { bubbles: true }));
  const blur = (el) => el.dispatchEvent(new win.Event('blur'));
  const keydown = (el, key) => el.dispatchEvent(new win.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
  return {
    dom, win, doc, $, qsa, errors, input, change, blur, keydown,
    click: (el) => el.click(),
    close: () => dom.window.close()
  };
}

async function waitEnabled(page) {
  return waitTrue(() => page.$('controlFieldset').disabled === false, 4000);
}
async function saved(page, srv, pred) {
  return waitTrue(() => page.$('saveState').textContent === '已保存' && (!pred || pred(srv.state.config)), 4000);
}
const regionTab = (page, key) => page.qsa('.region-tab').find((el) => el.dataset.region === key);
const modeSeg = (page, mode) => page.qsa('#modeGroup .seg').find((el) => el.dataset.mode === mode);
const sampleChip = (page, value) => page.qsa('.sample-toggle .chip').find((el) => el.dataset.sample === value);

(async () => {
  const srv = await startServer();
  try {
    // ---------------------------------------------------------------- main flow
    console.log('\n[1] initial state, 0.5.0 schema and DOM contract');
    srv.reset();
    let page = openPage(srv);
    let $ = page.$;
    let doc = page.doc;
    check('fieldset enabled after first poll', await waitEnabled(page));
    same('version badge', $('version').textContent, '0.5.0');
    same('talk tab title', $('tabTalk').getAttribute('title'), '电台与播客');
    includes('talk tab text includes radio and podcast', $('tabTalk').textContent, '电台 / 播客');
    same('region tab labels', page.qsa('.region-tab b').map((el) => el.textContent).join('|'), '电台|音乐|NPC|警察');
    same('mode readout', $('mode-readout').textContent, '双语');
    same('opacity readout', $('opacityVal').textContent, '94%');
    same('delay readout', $('delayVal').textContent, '0 ms');
    same('delay label is the global appearance delay', doc.querySelector('label[for="delay"]').textContent, '字幕延迟（出现前）');
    includes('delay hint includes police', $('delayHint').textContent, '电台 / 警察 / NPC');
    includes('delay hint points to per-region linger', $('delayHint').textContent, '延迟消失');
    check('visible checked', $('visible').checked === true);
    same('kind checkbox labels', page.qsa('#kindGroup .kind-pill').map((el) => el.textContent).join('|'), '电台|音乐|NPC|警察');
    same('kind checkbox data keys in canonical order', page.qsa('#kindGroup .kind-input').map((el) => el.dataset.kind).join(','), DEFAULT_KINDS.join(','));
    check('all recognition kinds checked by default', DEFAULT_KINDS.every((key) => $('kind-' + key).checked === true));
    same('kinds readout initial', $('kinds-readout').textContent, '已选 4 / 4');
    same('kinds group labelled by title', $('kindGroup').getAttribute('aria-labelledby'), 'kindsTitle');
    check('kinds inputs are locked while the worker is running', DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === true));
    includes('kinds hint explains the running lock', $('kindsHint').textContent, '识别运行中，停止识别后可修改类别');
    includes('global hint says four regions', doc.querySelector('#settingsTitle').closest('.panel-head').textContent, '同时作用于四个区域');
    check('old global font-size slider removed', $('fontSize') === null && $('fontSizeVal') === null);
    check('old max-width slider removed', $('maxWidth') === null && $('maxWidthVal') === null);
    check('old position group removed', $('posGroup') === null && $('pos-readout') === null);
    check('old preview card removed', $('previewCard') === null);
    check('old text gone', !doc.body.textContent.includes('字幕最大宽度'));
    check('lyric lines field hidden while talk is selected', $('lyricLinesField').hidden === true);
    check('lyric lines input is a number input', $('regionLyricLines') !== null && $('regionLyricLines').type === 'number');
    same('lyric lines field label', doc.querySelector('label[for="regionLyricLines"]').textContent, '显示歌词条数');
    same('lyric lines input min', $('regionLyricLines').min, '1');
    same('lyric lines input max', $('regionLyricLines').max, '7');
    same('lyric lines input step', $('regionLyricLines').step, '1');
    same('lyric lines input default', $('regionLyricLines').value, '3');
    same('lyric lines input unit', $('regionLyricLines').closest('.input-shell').querySelector('.unit').textContent, '条');
    same('region tab count', page.qsa('.region-tab').length, 4);
    same('region button count', page.qsa('.monitor .region').length, 4);
    check('region tabs have role=tab', page.qsa('.region-tab').every((el) => el.getAttribute('role') === 'tab'));
    same('four tabs reference the inspector', page.qsa('.region-tab[aria-controls="regionInspector"]').length, 4);
    same('region tab data keys', page.qsa('.region-tab').map((el) => el.dataset.region).join(','), REGION_KEYS.join(','));
    same('monitor region data keys', page.qsa('.monitor .region').map((el) => el.dataset.region).join(','), REGION_KEYS.join(','));
    check('all buttons have text or aria-label', page.qsa('button').every((b) => b.textContent.trim().length > 0 || b.getAttribute('aria-label')));
    check('all inputs have a label association or aria-label', page.qsa('input').every((i) => i.id && (doc.querySelector('label[for="' + i.id + '"]') || i.closest('label') || i.getAttribute('aria-label') || i.getAttribute('aria-labelledby'))));
    check('no external resources in markup', page.qsa('link[href],script[src],img,iframe,object,embed').length === 0);
    check('no external URLs in HTML', !/https?:\/\//.test(HTML));
    check('switch has no inline style attribute', !$('visible').hasAttribute('style'));
    check('no jsdom errors on boot', page.errors.length === 0, page.errors.join(' | '));

    same('work area note', $('workAreaNote').textContent, '工作区 1920 × 1080 · 逻辑像素');
    same('monitor aspect ratio', $('monitor').style.getPropertyValue('aspect-ratio'), '1920 / 1080');
    same('monitor unit fallback', $('monitor').style.getPropertyValue('--unit'), '0.3333333333333333');
    pct('talk left', $('regionTalk').style.left, 2.5000);
    pct('talk top', $('regionTalk').style.top, 46.2963);
    pct('talk width', $('regionTalk').style.width, 66.1458);
    pct('talk height', $('regionTalk').style.height, 18.5185);
    pct('music top', $('regionMusic').style.top, 2.2222);
    pct('music height', $('regionMusic').style.height, 27.7778);
    pct('npc top', $('regionNpc').style.top, 31.4815);
    pct('npc width', $('regionNpc').style.width, 42.7083);
    pct('npc height', $('regionNpc').style.height, 13.4259);
    pct('police left', $('regionPolice').style.left, 46.2500);
    pct('police top', $('regionPolice').style.top, 31.4815);
    pct('police width', $('regionPolice').style.width, 22.3958);
    pct('police height', $('regionPolice').style.height, 13.4259);
    same('talk preview font px', $('regionTalk').style.getPropertyValue('--fs-px'), '10.67px');
    same('police preview font px', $('regionPolice').style.getPropertyValue('--fs-px'), '10.00px');
    same('talk preview color var', $('regionTalk').style.getPropertyValue('--rc'), '#FFFFFF');
    same('music preview color var', $('regionMusic').style.getPropertyValue('--rc'), '#FFE4A3');
    same('npc preview color var', $('regionNpc').style.getPropertyValue('--rc'), '#DDF4FF');
    same('police preview color var', $('regionPolice').style.getPropertyValue('--rc'), '#FFE4D6');
    same('talk selected initially', $('regionTalk').classList.contains('selected'), true);
    same('talk tab selected initially', $('tabTalk').getAttribute('aria-selected'), 'true');
    same('tab roving tabindex selected 0', $('tabTalk').tabIndex, 0);
    same('tab roving tabindex music -1', $('tabMusic').tabIndex, -1);

    same('inspector title initial', $('regionTitle').textContent, '电台');
    includes('talk description focus on radio/podcast', $('regionDesc').textContent, '显示电台与播客字幕');
    includes('talk description points to the separate police region', $('regionDesc').textContent, '独立的“警察”区');
    same('inspector key initial', $('regionKey').textContent, 'talk');
    same('inspector region key', $('regionKey').textContent, 'talk');
    same('inspector X', $('regionX').value, '48');
    same('inspector Y', $('regionY').value, '500');
    same('inspector W', $('regionW').value, '1270');
    same('inspector H', $('regionH').value, '200');
    same('inspector font', $('regionFont').value, '32');
    same('inspector color text', $('regionColorText').value, '#FFFFFF');
    same('inspector color picker', $('regionColor').value, '#ffffff');
    same('inspector linger', $('regionLinger').value, '1');
    same('linger field label', doc.querySelector('label[for="regionLinger"]').textContent, '延迟消失');
    same('region X min', $('regionX').min, '0');
    same('region X max', $('regionX').max, '7680');
    same('region Y max', $('regionY').max, '4320');
    same('region W min', $('regionW').min, '200');
    same('region W max', $('regionW').max, '3840');
    same('region H min', $('regionH').min, '100');
    same('region H max', $('regionH').max, '2160');
    same('region font min', $('regionFont').min, '16');
    same('region font max', $('regionFont').max, '96');
    same('region linger min seconds', $('regionLinger').min, '0');
    same('region linger max seconds', $('regionLinger').max, '60');
    same('region linger step seconds', $('regionLinger').step, '0.1');
    check('inspector tabpanel labelled by selected tab', $('regionInspector').getAttribute('aria-labelledby') === 'tabTalk');

    includes('talk sample main is Chinese', $('talkMain').textContent, '欢迎收听自由城电台');
    includes('talk sample secondary is English', $('talkSec').textContent, 'Liberty Radio');
    check('talk sample main visible', $('talkMain').hidden === false);
    check('talk sample secondary visible', $('talkSec').hidden === false);
    includes('music sample previous line', $('musicPrev').textContent, '霓虹雨');
    includes('music sample current line', $('musicCurrent').textContent, '我们一路驶向晨光');
    includes('music sample next line', $('musicNext').textContent, '每个电台');
    includes('music sample secondary', $('musicSec').textContent, 'morning light');
    includes('music title sample', $('musicTitle').textContent, 'Midnight Drive');
    includes('npc sample main', $('npcMain').textContent, '电台塔');
    includes('npc sample secondary', $('npcSec').textContent, 'radio tower');
    includes('police sample main', $('policeMain').textContent, '已控制现场');
    includes('police sample secondary', $('policeSec').textContent, 'Scene under control');
    same('police sample label', $('policeLabel').textContent, '警察');
    check('music body visible initially', $('musicBody').hidden === false);
    check('music empty hidden initially', $('musicEmpty').hidden === true);
    check('monitor hidden message hidden', $('monitorHidden').hidden === true);
    check('clamp note hidden initially', $('previewClampNote').hidden === true);
    includes('mode note bilingual', $('previewModeNote').textContent, '双语');
    same('save state initial', $('saveState').textContent, '设置会自动保存');
    check('retry save hidden', $('retrySave').hidden === true);
    same('hotkeys rendered', page.qsa('#hotkeyList .hotkey').length, 3);
    same('detail caption', $('detail-caption').textContent, '正在显示 · 电台 · 有中文译文');
    same('font detail', $('detail-font').textContent, 'Noto Sans SC · 内置字体');
    same('resource summary loaded 4/4', $('st-res').textContent, '已加载 4/4');
    same('resource fallback lists police', $('sd-res').textContent, '电台 / 音乐 / NPC / 警察');
    includes('footer scope lists four resources', doc.querySelector('footer').textContent, '资源范围：电台 / 音乐 / NPC / 警察。');
    includes('footer says four regions are independent', doc.querySelector('footer').textContent, '四个字幕区域相互独立');
    includes('footer places police in its own region', doc.querySelector('footer').textContent, '独立的“警察”区');
    check('old police-disabled copy is gone', !doc.body.textContent.includes('警频未启用'));
    check('old three-region copy is gone', !doc.body.textContent.includes('三个区域') && !doc.body.textContent.includes('三个字幕区域'));
    check('old talk-as-police title gone', !doc.body.textContent.includes('电台 · 播客 / 警察 / 聊天'));

    // static DOM-id audit against inline script references
    const scriptMatch = HTML.match(/<script[^>]*>([\s\S]*?)<\/script>/);
    const scriptText = scriptMatch ? scriptMatch[1] : '';
    const staticIds = new Set(page.qsa('[id]').map((el) => el.id));
    const refs = Array.from(new Set(Array.from(scriptText.matchAll(/\$\('([^']+)'\)/g)).map((m) => m[1])));
    const missingRefs = refs.filter((id) => !staticIds.has(id));
    check('all direct $() ids exist in the DOM', missingRefs.length === 0, 'missing=' + missingRefs.join(','));
    same('no duplicate ids', page.qsa('[id]').length, staticIds.size);

    console.log('\n[1b] recognition kinds: canonical order, at-least-one guard and payload (after an explicit stop)');
    srv.state.status.worker = '已停止';
    check('kinds unlock when the worker has stopped', await waitTrue(() => DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === false), 3500));
    includes('stopped kinds hint points to the next recognition start', $('kindsHint').textContent, '下次开始识别时生效');
    page.click($('kind-music'));
    check('unchecking music saves the remaining kinds', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(['radio', 'npc', 'police'])));
    deep('kinds payload after unchecking music', srv.lastPost().enabled_kinds, ['radio', 'npc', 'police']);
    same('kinds readout after unchecking music', $('kinds-readout').textContent, '已选 3 / 4');
    check('music checkbox is off', $('kind-music').checked === false);
    same('kind error stays hidden after a valid change', $('kindsError').hidden, true);
    page.click($('kind-npc'));
    check('unchecking npc saves radio+police', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(['radio', 'police'])));
    page.click($('kind-police'));
    check('unchecking police leaves only radio', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(['radio'])));
    same('kinds readout with one kind left', $('kinds-readout').textContent, '已选 1 / 4');
    const kindPostsBefore = srv.posts().length;
    page.click($('kind-radio'));
    await sleep(300);
    check('last checked kind stays checked', $('kind-radio').checked === true);
    same('last kind guard shows error', $('kindsError').hidden, false);
    includes('last kind guard message', $('kindsError').textContent, '至少保留一个识别类别');
    same('last kind guard marks the checkbox invalid', $('kind-radio').getAttribute('aria-invalid'), 'true');
    same('last kind guard did not POST', srv.posts().length, kindPostsBefore);
    deep('last kind guard kept config', srv.state.config.enabled_kinds, ['radio']);
    same('kinds readout unchanged by last kind guard', $('kinds-readout').textContent, '已选 1 / 4');
    page.click($('kind-music'));
    check('checking another kind clears the guard and saves radio+music', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(['radio', 'music'])));
    check('kinds error cleared after a valid change', $('kindsError').hidden === true && !$('kind-radio').hasAttribute('aria-invalid'));
    page.click($('kind-npc'));
    check('checking npc saves radio+music+npc', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(['radio', 'music', 'npc'])));
    page.click($('kind-police'));
    check('checking police restores all four', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(DEFAULT_KINDS)));
    deep('kinds payload restored in canonical order', srv.lastPost().enabled_kinds, DEFAULT_KINDS);
    same('kinds readout restored', $('kinds-readout').textContent, '已选 4 / 4');

    console.log('\n[2] wire format: only the 0.5.0 config fields are posted');
    page.click(modeSeg(page, 'source_only'));
    check('source_only saves', await saved(page, srv, (c) => c.mode === 'source_only'));
    let post = srv.lastPost();
    deep('POST top-level keys', sortedKeys(post), ['delay_ms', 'enabled_kinds', 'mode', 'opacity', 'regions', 'visible']);
    deep('POST enabled_kinds default order', post.enabled_kinds, DEFAULT_KINDS);
    check('POST has no old top-level font_size', !Object.prototype.hasOwnProperty.call(post, 'font_size'));
    check('POST has no old top-level position', !Object.prototype.hasOwnProperty.call(post, 'position'));
    check('POST has no old top-level max_width_percent', !Object.prototype.hasOwnProperty.call(post, 'max_width_percent'));
    deep('POST region keys', sortedKeys(post.regions), ['music', 'npc', 'police', 'talk']);
    deep('POST talk keys', sortedKeys(post.regions.talk), ['color', 'font_size', 'height', 'linger_ms', 'lyric_lines', 'width', 'x', 'y']);
    deep('POST talk default values', post.regions.talk, DEFAULT_REGIONS.talk);
    deep('POST music default values', post.regions.music, DEFAULT_REGIONS.music);
    deep('POST npc default values', post.regions.npc, DEFAULT_REGIONS.npc);
    deep('POST police default values', post.regions.police, DEFAULT_REGIONS.police);
    includes('source_only preview main = source', $('talkMain').textContent, 'Liberty Radio');
    check('source_only preview secondary hidden', $('talkSec').hidden === true);
    includes('source_only music current = source', $('musicCurrent').textContent, 'We keep on driving');
    check('source_only music secondary hidden', $('musicSec').hidden === true);
    includes('source_only mode note', $('previewModeNote').textContent, '仅原文');
    page.click(modeSeg(page, 'bilingual'));
    check('bilingual saves', await saved(page, srv, (c) => c.mode === 'bilingual'));

    console.log('\n[3] mode + sample preview, including zh_only empty states');
    page.click(modeSeg(page, 'zh_only'));
    check('zh_only saves', await saved(page, srv, (c) => c.mode === 'zh_only'));
    page.click(sampleChip(page, 'no'));
    check('zh_only + untranslated: talk region marked empty', $('regionTalk').classList.contains('is-empty'));
    check('zh_only + untranslated: talk main hidden', $('talkMain').hidden === true);
    check('zh_only + untranslated: talk empty hint shown', $('talkEmpty').hidden === false);
    includes('talk empty hint text', $('talkEmpty').textContent, '仅中文');
    check('zh_only + untranslated: npc empty', $('regionNpc').classList.contains('is-empty') && $('npcMain').hidden === true);
    check('zh_only + untranslated: music body hidden', $('musicBody').hidden === true);
    check('zh_only + untranslated: music empty shown', $('musicEmpty').hidden === false);
    same('music empty text', $('musicEmpty').textContent, '暂无歌词');
    includes('zh_only mode note', $('previewModeNote').textContent, '仅中文');
    same('sample no pressed', sampleChip(page, 'no').getAttribute('aria-pressed'), 'true');
    same('sample yes not pressed', sampleChip(page, 'yes').getAttribute('aria-pressed'), 'false');
    page.click(sampleChip(page, 'yes'));
    check('zh_only + translated: talk not empty', !$('regionTalk').classList.contains('is-empty') && $('talkMain').hidden === false);
    includes('zh_only translated talk main', $('talkMain').textContent, '欢迎收听');
    check('zh_only translated talk secondary hidden', $('talkSec').hidden === true);
    check('zh_only translated music body shown', $('musicBody').hidden === false && $('musicEmpty').hidden === true);
    includes('zh_only translated music current', $('musicCurrent').textContent, '我们一路驶向晨光');
    check('zh_only translated music secondary hidden', $('musicSec').hidden === true);

    page.click(modeSeg(page, 'zh_priority'));
    check('zh_priority saves', await saved(page, srv, (c) => c.mode === 'zh_priority'));
    page.click(sampleChip(page, 'no'));
    includes('zh_priority untranslated falls back to source', $('talkMain').textContent, 'Liberty Radio');
    check('zh_priority fallback has no secondary', $('talkSec').hidden === true);
    page.click(sampleChip(page, 'yes'));
    includes('zh_priority translated main', $('talkMain').textContent, '欢迎收听');
    check('zh_priority translated no secondary', $('talkSec').hidden === true);
    page.click(modeSeg(page, 'bilingual'));
    check('bilingual saves again', await saved(page, srv, (c) => c.mode === 'bilingual'));

    console.log('\n[4] selecting regions via tabs, monitor buttons and keyboard');
    page.click(regionTab(page, 'music'));
    same('music inspector title', $('regionTitle').textContent, '音乐');
    same('music inspector key', $('regionKey').textContent, 'music');
    same('music X field', $('regionX').value, '48');
    same('music Y field', $('regionY').value, '24');
    same('music W field', $('regionW').value, '1270');
    same('music H field', $('regionH').value, '300');
    same('music font field', $('regionFont').value, '36');
    same('music color text field', $('regionColorText').value, '#FFE4A3');
    same('music color picker field', $('regionColor').value, '#ffe4a3');
    same('music linger field', $('regionLinger').value, '1');
    check('music shows the lyric lines field', $('lyricLinesField').hidden === false);
    same('music lyric lines field default', $('regionLyricLines').value, '3');
    same('music tab aria-selected', $('tabMusic').getAttribute('aria-selected'), 'true');
    same('talk tab aria-selected false', $('tabTalk').getAttribute('aria-selected'), 'false');
    same('music monitor aria-pressed', $('regionMusic').getAttribute('aria-pressed'), 'true');
    same('talk monitor aria-pressed false', $('regionTalk').getAttribute('aria-pressed'), 'false');
    check('music region selected class', $('regionMusic').classList.contains('selected') && !$('regionTalk').classList.contains('selected'));
    same('inspector labelled by music tab', $('regionInspector').getAttribute('aria-labelledby'), 'tabMusic');

    page.click($('regionNpc'));
    same('npc inspector title', $('regionTitle').textContent, 'NPC');
    check('npc hides the lyric lines field', $('lyricLinesField').hidden === true);
    same('npc inspector key', $('regionKey').textContent, 'npc');
    same('npc X field', $('regionX').value, '48');
    same('npc Y field', $('regionY').value, '340');
    same('npc W field', $('regionW').value, '820');
    same('npc H field', $('regionH').value, '145');
    same('npc font field', $('regionFont').value, '30');
    same('npc color text field', $('regionColorText').value, '#DDF4FF');
    same('npc linger field', $('regionLinger').value, '1');
    same('npc tab aria-selected', $('tabNpc').getAttribute('aria-selected'), 'true');
    same('npc region aria-pressed', $('regionNpc').getAttribute('aria-pressed'), 'true');
    check('npc selected class', $('regionNpc').classList.contains('selected'));

    page.click(regionTab(page, 'police'));
    same('police inspector title', $('regionTitle').textContent, '警察');
    check('police hides the lyric lines field', $('lyricLinesField').hidden === true);
    same('police inspector key', $('regionKey').textContent, 'police');
    same('police X field', $('regionX').value, '888');
    same('police Y field', $('regionY').value, '340');
    same('police W field', $('regionW').value, '430');
    same('police H field', $('regionH').value, '145');
    same('police font field', $('regionFont').value, '30');
    same('police color text field', $('regionColorText').value, '#FFE4D6');
    same('police linger field', $('regionLinger').value, '1');
    same('police tab aria-selected', $('tabPolice').getAttribute('aria-selected'), 'true');
    same('police monitor aria-pressed', $('regionPolice').getAttribute('aria-pressed'), 'true');
    check('police selected class', $('regionPolice').classList.contains('selected'));
    same('inspector labelled by police tab', $('regionInspector').getAttribute('aria-labelledby'), 'tabPolice');
    includes('police inspector description mentions police and mixed audio', $('regionDesc').textContent, '警察警频与多路混音');

    $('tabNpc').focus();
    page.keydown($('tabNpc'), 'ArrowRight');
    same('ArrowRight moves from npc to police', $('tabPolice').getAttribute('aria-selected'), 'true');
    same('ArrowRight focuses new tab', doc.activeElement, $('tabPolice'));
    page.keydown($('tabPolice'), 'ArrowRight');
    same('ArrowRight wraps from police to talk', $('tabTalk').getAttribute('aria-selected'), 'true');
    same('wrapped tab receives focus', doc.activeElement, $('tabTalk'));
    page.keydown($('tabTalk'), 'End');
    same('End selects last tab (police)', $('tabPolice').getAttribute('aria-selected'), 'true');
    page.keydown($('tabPolice'), 'Home');
    same('Home selects first tab', $('tabTalk').getAttribute('aria-selected'), 'true');
    page.keydown($('tabTalk'), 'ArrowRight');
    same('ArrowRight selects music', $('tabMusic').getAttribute('aria-selected'), 'true');
    page.click(regionTab(page, 'talk'));
    check('talk hides the lyric lines field again', $('lyricLinesField').hidden === true);

    console.log('\n[5] inspector numeric fields drive preview and per-field saves');
    page.input($('regionX'), 100);
    check('X=100 saves', await saved(page, srv, (c) => c.regions.talk.x === 100));
    pct('X=100 preview left', $('regionTalk').style.left, 5.2083);
    same('X field after save', $('regionX').value, '100');
    page.input($('regionY'), 400);
    check('Y=400 saves', await saved(page, srv, (c) => c.regions.talk.y === 400));
    pct('Y=400 preview top', $('regionTalk').style.top, 37.0370);
    page.input($('regionW'), 800);
    check('W=800 saves', await saved(page, srv, (c) => c.regions.talk.width === 800));
    pct('W=800 preview width', $('regionTalk').style.width, 41.6667);
    page.input($('regionH'), 320);
    check('H=320 saves', await saved(page, srv, (c) => c.regions.talk.height === 320));
    pct('H=320 preview height', $('regionTalk').style.height, 29.6296);
    page.input($('regionFont'), 48);
    check('font=48 saves', await saved(page, srv, (c) => c.regions.talk.font_size === 48));
    same('font=48 preview font px', $('regionTalk').style.getPropertyValue('--fs-px'), '16.00px');
    deep('only the selected talk region changed', srv.state.config.regions.music, DEFAULT_REGIONS.music);
    deep('npc region untouched', srv.state.config.regions.npc, DEFAULT_REGIONS.npc);
    deep('police region untouched', srv.state.config.regions.police, DEFAULT_REGIONS.police);
    check('talk changes persisted in state', srv.state.config.regions.talk.x === 100 && srv.state.config.regions.talk.y === 400 &&
      srv.state.config.regions.talk.width === 800 && srv.state.config.regions.talk.height === 320 &&
      srv.state.config.regions.talk.font_size === 48 && srv.state.config.regions.talk.linger_ms === 1000);

    console.log('\n[6] invalid numbers are blocked, then clamped on blur');
    let postsBefore = srv.posts().length;
    page.input($('regionW'), 199);
    check('width=199 marked invalid', $('regionW').getAttribute('aria-invalid') === 'true');
    check('width=199 error shown', $('regionError').hidden === false);
    includes('width=199 error text', $('regionError').textContent, '宽度需在 200–3840 之间');
    check('width=199 field shell marked invalid', $('regionW').closest('.input-shell').classList.contains('invalid'));
    await sleep(300);
    same('width=199 did not POST', srv.posts().length, postsBefore);
    same('width=199 did not change config', srv.state.config.regions.talk.width, 800);
    page.blur($('regionW'));
    check('blur clamps width 199 to 200 and saves', await saved(page, srv, (c) => c.regions.talk.width === 200));
    same('width field shows clamped 200', $('regionW').value, '200');
    check('error cleared after blur clamp', $('regionError').hidden === true && !$('regionW').hasAttribute('aria-invalid'));

    page.input($('regionX'), 99999);
    check('X=99999 marked invalid', $('regionX').getAttribute('aria-invalid') === 'true');
    includes('X=99999 error text', $('regionError').textContent, 'X 坐标需在 0–7680 之间');
    page.blur($('regionX'));
    check('blur clamps X 99999 to 7680 and saves', await saved(page, srv, (c) => c.regions.talk.x === 7680));
    same('X field shows clamped 7680', $('regionX').value, '7680');
    pct('X=7680 clamps preview left to right edge', $('regionTalk').style.left, 89.5833);
    check('X=7680 shows clamp note', $('previewClampNote').hidden === false);

    page.input($('regionX'), '');
    check('empty X marked invalid', $('regionX').getAttribute('aria-invalid') === 'true');
    page.blur($('regionX'));
    await sleep(100);
    same('empty X reverts to current value', $('regionX').value, '7680');
    check('empty X error cleared', $('regionError').hidden === true);

    page.click($('resetRegion'));
    check('reset talk region saves defaults', await saved(page, srv, (c) => JSON.stringify(c.regions.talk) === JSON.stringify(DEFAULT_REGIONS.talk)));
    same('reset X field', $('regionX').value, '48');
    same('reset Y field', $('regionY').value, '500');
    same('reset W field', $('regionW').value, '1270');
    same('reset H field', $('regionH').value, '200');
    same('reset font field', $('regionFont').value, '32');
    same('reset color text', $('regionColorText').value, '#FFFFFF');
    same('reset linger field', $('regionLinger').value, '1');
    check('reset clears clamp note', $('previewClampNote').hidden === true);

    console.log('\n[7] color picker + #RRGGBB text field');
    page.input($('regionColorText'), '#12abef');
    check('lowercase color text saves uppercase', await saved(page, srv, (c) => c.regions.talk.color === '#12ABEF'));
    same('color text normalized to uppercase', $('regionColorText').value, '#12ABEF');
    same('color picker synced lowercase', $('regionColor').value, '#12abef');
    same('preview --rc updated', $('regionTalk').style.getPropertyValue('--rc'), '#12ABEF');
    same('tab swatch --rc updated', $('tabTalk').style.getPropertyValue('--rc'), '#12ABEF');
    page.input($('regionColor'), '#00ff88');
    check('color picker saves uppercase', await saved(page, srv, (c) => c.regions.talk.color === '#00FF88'));
    same('color text synced from picker', $('regionColorText').value, '#00FF88');
    postsBefore = srv.posts().length;
    page.input($('regionColorText'), '#12345');
    check('invalid color text marked invalid', $('regionColorText').getAttribute('aria-invalid') === 'true');
    check('invalid color error shown', $('regionError').hidden === false);
    includes('invalid color error text', $('regionError').textContent, '#RRGGBB');
    await sleep(300);
    same('invalid color did not POST', srv.posts().length, postsBefore);
    same('invalid color did not change config', srv.state.config.regions.talk.color, '#00FF88');
    page.blur($('regionColorText'));
    same('blur reverts invalid color text', $('regionColorText').value, '#00FF88');
    check('invalid color error cleared after blur', $('regionError').hidden === true);
    page.click($('resetRegion'));
    check('reset restores default color', await saved(page, srv, (c) => c.regions.talk.color === '#FFFFFF'));

    console.log('\n[8] global opacity / delay / visible / save failure');
    page.input($('opacity'), 50);
    same('opacity readout 50', $('opacityVal').textContent, '50%');
    same('preview --opacity 0.5', $('monitor').style.getPropertyValue('--opacity'), '0.5');
    check('opacity 50 saves 0.5', await saved(page, srv, (c) => Math.abs(c.opacity - 0.5) < 1e-9));
    page.input($('opacity'), 94);
    check('opacity restored 0.94', await saved(page, srv, (c) => Math.abs(c.opacity - 0.94) < 1e-9));
    page.input($('delay'), 1500);
    same('delay readout +1500 ms', $('delayVal').textContent, '+1500 ms');
    same('delay aria text', $('delay').getAttribute('aria-valuetext'), '延迟 1500 毫秒');
    check('delay 1500 saves', await saved(page, srv, (c) => c.delay_ms === 1500));
    page.input($('delay'), 0);
    check('delay back to 0', await saved(page, srv, (c) => c.delay_ms === 0));

    page.click($('visible'));
    check('visible false saves', await saved(page, srv, (c) => c.visible === false));
    check('visible false hides all regions', $('regionTalk').hidden && $('regionMusic').hidden && $('regionNpc').hidden && $('regionPolice').hidden);
    check('visible false shows monitor message', $('monitorHidden').hidden === false);
    page.click($('visible'));
    check('visible true saves', await saved(page, srv, (c) => c.visible === true));
    check('visible true shows all regions', !$('regionTalk').hidden && !$('regionMusic').hidden && !$('regionNpc').hidden && !$('regionPolice').hidden);
    check('visible true hides monitor message', $('monitorHidden').hidden === true);

    srv.failConfig = true;
    page.input($('opacity'), 60);
    check('save failure message appears', await waitTrue(() => $('saveState').textContent.startsWith('保存失败：'), 3000));
    includes('save failure includes server error', $('saveState').textContent, '模拟保存失败');
    check('retry save button shown on failure', $('retrySave').hidden === false);
    srv.failConfig = false;
    page.click($('retrySave'));
    check('retry save succeeds', await saved(page, srv, (c) => Math.abs(c.opacity - 0.6) < 1e-9));
    check('retry save button hidden after success', $('retrySave').hidden === true);
    page.input($('opacity'), 94);
    check('opacity restored again', await saved(page, srv, (c) => Math.abs(c.opacity - 0.94) < 1e-9));

    console.log('\n[9] disconnect disables controls; retry reconnects');
    srv.stateFail = true;
    check('disconnect banner appears', await waitTrue(() => $('connBanner').hidden === false, 3500));
    check('disconnect disables fieldset', $('controlFieldset').disabled === true);
    check('status strip marked stale', $('statusStrip').classList.contains('stale'));
    srv.stateFail = false;
    page.click($('retryConn'));
    check('retry reconnects', await waitTrue(() => $('connBanner').hidden === true && $('controlFieldset').disabled === false, 3500));
    check('status strip fresh after reconnect', !$('statusStrip').classList.contains('stale'));

    console.log('\n[10] quit dialog -> ended state');
    page.click($('quitBtn'));
    check('quit dialog opened', $('quitDialog').hasAttribute('open'));
    $('quitDialog').close('confirm');
    check('ended view shown after quit', await waitTrue(() => $('endedView').hidden === false, 3500));
    check('app view hidden after quit', $('appView').hidden === true);
    check('body is-ended class', doc.body.classList.contains('is-ended'));
    same('document title after quit', doc.title, 'VeyraSub 已退出');
    same('ended title focused', doc.activeElement, $('endedTitle'));
    check('quit action posted', srv.actions.some((a) => a && a.action === 'quit'));
    check('no jsdom errors in main flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    // ---------------------------------------------------------------- old config fallback
    console.log('\n[11] old flat config (no regions) falls back to defaults and posts only v2 schema');
    srv.reset({ config: { font_size: 44, opacity: 0.8, position: 'top', mode: 'zh_priority', delay_ms: 250, max_width_percent: 80, visible: true } });
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('old config page enabled', await waitEnabled(page));
    same('old config: mode preserved', $('mode-readout').textContent, '中文优先');
    same('old config: opacity preserved', $('opacityVal').textContent, '80%');
    same('old config: delay preserved', $('delayVal').textContent, '+250 ms');
    same('old config: talk X default', $('regionX').value, '48');
    same('old config: talk Y default', $('regionY').value, '500');
    same('old config: talk W default', $('regionW').value, '1270');
    same('old config: talk H default', $('regionH').value, '200');
    same('old config: talk font default (not 44)', $('regionFont').value, '32');
    same('old config: talk color default', $('regionColorText').value, '#FFFFFF');
    same('old config: talk linger default', $('regionLinger').value, '1');
    same('old config: missing enabled_kinds defaults to all', $('kinds-readout').textContent, '已选 4 / 4');
    page.click(regionTab(page, 'music'));
    same('old config: music W default', $('regionW').value, '1270');
    same('old config: music font default', $('regionFont').value, '36');
    same('old config: music lyric lines default', $('regionLyricLines').value, '3');
    page.click(regionTab(page, 'npc'));
    same('old config: npc W default', $('regionW').value, '820');
    page.click(regionTab(page, 'police'));
    same('old config: police X default', $('regionX').value, '888');
    same('old config: police W default', $('regionW').value, '430');
    same('old config: police color default', $('regionColorText').value, '#FFE4D6');
    same('old config: police linger default', $('regionLinger').value, '1');
    page.click(regionTab(page, 'talk'));
    page.input($('regionX'), 100);
    check('old config: edit saves', await saved(page, srv, (c) => c.regions && c.regions.talk.x === 100));
    post = srv.lastPost();
    deep('old config POST top-level keys', sortedKeys(post), ['delay_ms', 'enabled_kinds', 'mode', 'opacity', 'regions', 'visible']);
    check('old config POST has no old flat fields', !('font_size' in post) && !('position' in post) && !('max_width_percent' in post));
    deep('old config POST enabled_kinds defaults to all four', post.enabled_kinds, DEFAULT_KINDS);
    deep('old config POST regions complete', sortedKeys(post.regions), ['music', 'npc', 'police', 'talk']);
    deep('old config POST music defaults', post.regions.music, DEFAULT_REGIONS.music);
    deep('old config POST npc defaults', post.regions.npc, DEFAULT_REGIONS.npc);
    deep('old config POST police defaults', post.regions.police, DEFAULT_REGIONS.police);
    same('old config POST keeps opacity', post.opacity, 0.8);
    same('old config POST keeps delay', post.delay_ms, 250);
    same('old config POST keeps mode', post.mode, 'zh_priority');
    check('no jsdom errors in old config flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    // ---------------------------------------------------------------- small work area + live update
    console.log('\n[12] work_area scaling, clamping and live work_area update');
    const smallConfig = {
      opacity: 0.94, mode: 'bilingual', delay_ms: 0, visible: true,
      regions: clone(DEFAULT_REGIONS)
    };
    smallConfig.regions.talk.x = 1200;
    smallConfig.regions.talk.y = 900;
    srv.reset({ config: smallConfig, work_area: { width: 1280, height: 720 } });
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('small work area page enabled', await waitEnabled(page));
    same('small work area note', $('workAreaNote').textContent, '工作区 1280 × 720 · 逻辑像素');
    same('small work area aspect ratio', $('monitor').style.getPropertyValue('aspect-ratio'), '1280 / 720');
    same('small work area unit fallback', $('monitor').style.getPropertyValue('--unit'), '0.5');
    pct('talk effective left = clamp(1200, 0, 10)/1280', $('regionTalk').style.left, 0.7813);
    pct('talk effective top = clamp(900, 0, 520)/720', $('regionTalk').style.top, 72.2222);
    pct('talk effective width unchanged 1270/1280', $('regionTalk').style.width, 99.2188);
    pct('talk effective height unchanged 200/720', $('regionTalk').style.height, 27.7778);
    same('inspector still shows raw X', $('regionX').value, '1200');
    same('inspector still shows raw Y', $('regionY').value, '900');
    same('talk preview font px at 0.5 scale', $('regionTalk').style.getPropertyValue('--fs-px'), '16.00px');
    check('clamp note shown for out-of-area region', $('previewClampNote').hidden === false);
    includes('clamp note text', $('previewClampNote').textContent, '收拢');

    srv.state.work_area = { width: 2560, height: 1440 };
    check('work area live update reflected', await waitTrue(() => $('workAreaNote').textContent === '工作区 2560 × 1440 · 逻辑像素', 3500));
    same('aspect ratio updated live', $('monitor').style.getPropertyValue('aspect-ratio'), '2560 / 1440');
    pct('talk raw left now in bounds', $('regionTalk').style.left, 46.8750);
    pct('talk raw top now in bounds', $('regionTalk').style.top, 62.5000);
    check('clamp note hidden once work area covers all regions', $('previewClampNote').hidden === true);
    same('inspector X unchanged after work area update', $('regionX').value, '1200');
    check('no jsdom errors in work area flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    // ---------------------------------------------------------------- normalize / missing work_area
    console.log('\n[13] invalid and partial regions normalize; missing work_area falls back to 1920x1080');
    srv.reset({
      config: {
        opacity: 0.5, mode: 'zh_only', delay_ms: 9999, visible: true,
        enabled_kinds: ['police', 'bogus', 'radio', 'police'],
        regions: {
          talk: { x: -5, y: 99999, width: 1, height: 99999, font_size: 5, color: 'red', linger_ms: 999999 },
          music: null,
          npc: { x: 'abc', color: '#abcdef', linger_ms: -50 },
          police: { x: 900, y: 360, width: 500, height: 150, font_size: 31, color: '#ffeecc', linger_ms: 12345 }
        }
      },
      work_area: undefined
    });
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('invalid config page enabled', await waitEnabled(page));
    same('invalid config: opacity clamped', $('opacityVal').textContent, '50%');
    same('invalid config: delay clamped to 5000', $('delayVal').textContent, '+5000 ms');
    same('invalid config: mode kept', $('mode-readout').textContent, '仅中文');
    same('invalid config: kinds normalized and canonical', $('kinds-readout').textContent, '已选 2 / 4');
    deep('invalid config: only valid kinds remained checked', DEFAULT_KINDS.map((key) => $('kind-' + key).checked), [true, false, false, true]);
    same('invalid talk x clamped to 0', $('regionX').value, '0');
    same('invalid talk y clamped to 4320', $('regionY').value, '4320');
    same('invalid talk width clamped to 200', $('regionW').value, '200');
    same('invalid talk height clamped to 2160', $('regionH').value, '2160');
    same('invalid talk font clamped to 16', $('regionFont').value, '16');
    same('invalid talk color falls back to default', $('regionColorText').value, '#FFFFFF');
    same('invalid talk linger clamped to 60 seconds', $('regionLinger').value, '60');
    page.click(regionTab(page, 'music'));
    same('null music region falls back to default X', $('regionX').value, '48');
    same('null music region falls back to default width', $('regionW').value, '1270');
    same('null music region falls back to default color', $('regionColorText').value, '#FFE4A3');
    same('null music region falls back to default linger', $('regionLinger').value, '1');
    same('null music region falls back to default lyric lines', $('regionLyricLines').value, '3');
    page.click(regionTab(page, 'npc'));
    same('partial npc: missing x falls back to 48', $('regionX').value, '48');
    same('partial npc: missing width falls back to 820', $('regionW').value, '820');
    same('partial npc: missing font falls back to 30', $('regionFont').value, '30');
    same('partial npc: valid lowercase color upper-cased', $('regionColorText').value, '#ABCDEF');
    same('partial npc: negative linger clamped to 0', $('regionLinger').value, '0');
    page.click(regionTab(page, 'police'));
    same('partial police: X backfilled', $('regionX').value, '900');
    same('partial police: W backfilled', $('regionW').value, '500');
    same('partial police: lowercase color upper-cased', $('regionColorText').value, '#FFEECC');
    same('partial police: linger 12345ms shown as 12.345 s', $('regionLinger').value, '12.345');
    same('missing work_area note', $('workAreaNote').textContent, '按 1920 × 1080 估算 · 未获取到工作区');
    same('missing work_area uses fallback aspect ratio', $('monitor').style.getPropertyValue('aspect-ratio'), '1920 / 1080');
    check('invalid config shows clamp note', $('previewClampNote').hidden === false);
    check('no jsdom errors in normalize flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    // ---------------------------------------------------------------- police source kind
    console.log('\n[14] police source kind maps to 警察 in the live caption detail');
    const policeState = freshState();
    policeState.status.source_kind = 'police';
    srv.reset({ status: policeState.status });
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('police state page enabled', await waitEnabled(page));
    same('police caption label', $('detail-caption').textContent, '正在显示 · 警察 · 有中文译文');
    srv.state.status.translation_available = false;
    check('police caption updates to source-only', await waitTrue(() => $('detail-caption').textContent === '正在显示 · 警察 · 仅原文', 3500));
    srv.state.status.source_kind = 'mixed';
    srv.state.status.translation_available = true;
    check('mixed source kind still maps to 对话', await waitTrue(() => $('detail-caption').textContent === '正在显示 · 对话 · 有中文译文', 3500));
    srv.state.status.source_kind = 'npc';
    check('npc source kind maps to NPC', await waitTrue(() => $('detail-caption').textContent === '正在显示 · NPC · 有中文译文', 3500));
    check('no jsdom errors in police flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    // ---------------------------------------------------------------- enabled_kinds load/empty
    console.log('\n[15] 0.5.0 enabled_kinds loads a saved subset; empty list falls back to all four');
    const savedKinds = clone(freshState().config);
    savedKinds.enabled_kinds = ['police', 'radio'];
    srv.reset({ config: savedKinds });
    srv.state.status.worker = '已停止';
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('saved kinds subset page enabled', await waitEnabled(page));
    check('saved kinds subset unlocks when the worker is stopped', await waitTrue(() => $('kind-music').disabled === false, 3500));
    same('saved kinds subset readout', $('kinds-readout').textContent, '已选 2 / 4');
    deep('saved kinds subset checked', DEFAULT_KINDS.map((key) => $('kind-' + key).checked), [true, false, false, true]);
    page.click($('kind-music'));
    check('adding a kind posts canonical payload', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(['radio', 'music', 'police'])));
    deep('posted kinds sorted into canonical order', srv.lastPost().enabled_kinds, ['radio', 'music', 'police']);
    page.close();

    const emptyKinds = clone(freshState().config);
    emptyKinds.enabled_kinds = [];
    srv.reset({ config: emptyKinds });
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('empty kinds page enabled', await waitEnabled(page));
    same('empty kinds falls back to all four', $('kinds-readout').textContent, '已选 4 / 4');
    check('empty kinds checks all boxes', DEFAULT_KINDS.every((key) => $('kind-' + key).checked));
    page.close();

    // ---------------------------------------------------------------- per-region linger
    console.log('\n[16] 0.5.0 per-region linger: 1s defaults, seconds→ms, bounds, blur clamp, reset and live backfill');
    srv.reset();
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('linger flow page enabled', await waitEnabled(page));
    for (const key of REGION_KEYS) {
      page.click(regionTab(page, key));
      same(key + ' linger defaults to 1 second', $('regionLinger').value, '1');
      same(key + ' linger input unit suffix', $('regionLinger').closest('.input-shell').querySelector('.unit').textContent, 's');
    }
    page.click(regionTab(page, 'music'));
    page.input($('regionLinger'), '2.5');
    check('music linger 2.5 s saves 2500 ms', await saved(page, srv, (c) => c.regions.music.linger_ms === 2500));
    same('music linger field stays 2.5', $('regionLinger').value, '2.5');
    same('only music linger changed (talk)', srv.state.config.regions.talk.linger_ms, 1000);
    same('npc linger untouched by music edit', srv.state.config.regions.npc.linger_ms, 1000);
    same('police linger untouched by music edit', srv.state.config.regions.police.linger_ms, 1000);
    page.input($('regionLinger'), '0');
    check('music linger lower bound 0 s saves 0 ms', await saved(page, srv, (c) => c.regions.music.linger_ms === 0));
    page.input($('regionLinger'), '60');
    check('music linger upper bound 60 s saves 60000 ms', await saved(page, srv, (c) => c.regions.music.linger_ms === 60000));
    const lingerPostsBefore = srv.posts().length;
    page.input($('regionLinger'), '60.1');
    check('linger above 60 s is marked invalid', $('regionLinger').getAttribute('aria-invalid') === 'true');
    check('linger above 60 s shows an error', $('regionError').hidden === false);
    includes('linger upper-bound error text', $('regionError').textContent, '延迟消失需在 0–60 秒之间');
    await sleep(300);
    same('linger above 60 s did not POST', srv.posts().length, lingerPostsBefore);
    same('linger above 60 s did not change config', srv.state.config.regions.music.linger_ms, 60000);
    page.blur($('regionLinger'));
    await sleep(120);
    same('blur clamps linger 60.1 back to 60', $('regionLinger').value, '60');
    check('linger error cleared after blur', $('regionError').hidden === true && !$('regionLinger').hasAttribute('aria-invalid'));
    page.input($('regionLinger'), '-0.1');
    check('negative linger is marked invalid', $('regionLinger').getAttribute('aria-invalid') === 'true');
    page.blur($('regionLinger'));
    check('blur clamps negative linger to 0 and saves', await saved(page, srv, (c) => c.regions.music.linger_ms === 0));
    same('linger field shows clamped 0', $('regionLinger').value, '0');
    page.click(regionTab(page, 'npc'));
    page.input($('regionLinger'), '0.25');
    check('npc linger 0.25 s saves 250 ms', await saved(page, srv, (c) => c.regions.npc.linger_ms === 250));
    page.click(regionTab(page, 'police'));
    page.input($('regionLinger'), '12.3');
    check('police linger 12.3 s saves 12300 ms', await saved(page, srv, (c) => c.regions.police.linger_ms === 12300));
    page.click(regionTab(page, 'talk'));
    page.input($('regionLinger'), '1.5');
    check('talk linger 1.5 s saves 1500 ms', await saved(page, srv, (c) => c.regions.talk.linger_ms === 1500));
    for (const [key, expected] of [['music', '0'], ['npc', '0.25'], ['police', '12.3'], ['talk', '1.5']]) {
      page.click(regionTab(page, key));
      same(key + ' linger reads back after switching tabs', $('regionLinger').value, expected);
    }
    page.click($('resetRegion'));
    check('reset talk restores linger 1000 ms and other talk defaults', await saved(page, srv, (c) => JSON.stringify(c.regions.talk) === JSON.stringify(DEFAULT_REGIONS.talk)));
    same('reset talk shows linger 1', $('regionLinger').value, '1');
    same('reset talk leaves npc linger at 250 ms', srv.state.config.regions.npc.linger_ms, 250);
    page.click(regionTab(page, 'police'));
    srv.state.config.regions.police.linger_ms = 4200;
    check('server-side linger change syncs back to the field', await waitTrue(() => $('regionLinger').value === '4.2', 3500));
    check('no jsdom errors in linger flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    // ---------------------------------------------------------------- worker-state kind lock
    console.log('\n[17] kinds lock during recognition; only an explicit stop unlocks them');
    const nonStoppedWorkers = ['运行中', '启动中…', '加载资源中…', '加载中…', '演示模式', '已退出，准备重启…'];
    for (const workerState of nonStoppedWorkers) {
      srv.reset();
      srv.state.status.worker = workerState;
      page = openPage(srv); $ = page.$; doc = page.doc;
      check('worker=' + workerState + ': fieldset still enabled', await waitEnabled(page));
      check('worker=' + workerState + ': all four kinds locked', await waitTrue(() => DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === true), 3500));
      includes('worker=' + workerState + ': locked hint shown', $('kindsHint').textContent, '识别运行中，停止识别后可修改类别');
      page.close();
    }

    srv.reset();
    srv.state.status.worker = '运行中';
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('lock flow initial page enabled', await waitEnabled(page));
    check('lock flow initial kinds locked', DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === true));
    check('lock flow leaves other settings enabled', $('visible').disabled === false && $('opacity').disabled === false && $('regionX').disabled === false && $('regionLinger').disabled === false);
    const lockPostsBefore = srv.posts().length;
    page.click($('kind-music'));
    $('kind-music').checked = false;
    page.change($('kind-music'));
    await sleep(260);
    same('locked click/change does not POST', srv.posts().length, lockPostsBefore);
    deep('locked click/change does not change server config', srv.state.config.enabled_kinds, DEFAULT_KINDS);
    check('locked display restores the checked state', $('kind-music').checked === true);
    page.input($('regionLinger'), '2');
    check('region linger can still be changed while recognition is running', await saved(page, srv, (c) => c.regions.talk.linger_ms === 2000));
    check('other-setting save leaves kinds locked', DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === true));

    srv.state.status.worker = '已停止';
    check('stopped worker unlocks all four kinds', await waitTrue(() => DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === false), 3500));
    includes('stopped hint says the change applies at the next start', $('kindsHint').textContent, '下次开始识别时生效');
    page.click($('kind-music'));
    check('stopped worker permits changing kinds', await saved(page, srv, (c) => JSON.stringify(c.enabled_kinds) === JSON.stringify(['radio', 'npc', 'police'])));
    srv.state.status.worker = '启动中…';
    check('a restarting worker locks the kinds again', await waitTrue(() => DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === true), 3500));
    deep('checked kinds survive a running relock', DEFAULT_KINDS.map((key) => $('kind-' + key).checked), [true, false, true, true]);
    const relockPostsBefore = srv.posts().length;
    page.click($('kind-npc'));
    $('kind-npc').checked = false;
    page.change($('kind-npc'));
    await sleep(260);
    same('relocked click/change does not POST', srv.posts().length, relockPostsBefore);
    deep('relocked server kinds stay as saved', srv.state.config.enabled_kinds, ['radio', 'npc', 'police']);
    check('relocked display restores the saved checks', $('kind-npc').checked === true);
    check('no jsdom errors in lock flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    srv.reset();
    srv.stateFail = true;
    page = openPage(srv); $ = page.$;
    check('initial disconnected state locks the kinds', DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === true));
    check('initial disconnected state locks the fieldset', $('controlFieldset').disabled === true);
    includes('initial disconnected hint is the lock hint', $('kindsHint').textContent, '识别运行中，停止识别后可修改类别');
    page.close();

    srv.reset();
    srv.state.status.worker = '已停止';
    page = openPage(srv); $ = page.$;
    check('disconnect test starts unlocked', await waitTrue(() => DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === false), 3500));
    srv.stateFail = true;
    check('losing the settings service locks the kinds again', await waitTrue(() => DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === true), 3500));
    srv.stateFail = false;
    check('reconnect with a stopped worker unlocks the kinds', await waitTrue(() => DEFAULT_KINDS.every((key) => $('kind-' + key).disabled === false), 3500));
    page.close();

    // ---------------------------------------------------------------- music lyric lines
    console.log('\n[18] 0.6.1 music lyric lines: music-only field, integer validation, clamp, reset and live sync');
    srv.reset();
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('lyric lines flow page enabled', await waitEnabled(page));
    page.click(regionTab(page, 'music'));
    check('music reveals the lyric lines field', $('lyricLinesField').hidden === false);
    same('music lyric lines field default 3', $('regionLyricLines').value, '3');
    page.click(regionTab(page, 'npc'));
    check('npc hides the lyric lines field', $('lyricLinesField').hidden === true);
    page.click(regionTab(page, 'police'));
    check('police hides the lyric lines field', $('lyricLinesField').hidden === true);
    page.click(regionTab(page, 'talk'));
    check('talk hides the lyric lines field', $('lyricLinesField').hidden === true);
    page.click(regionTab(page, 'music'));

    page.input($('regionLyricLines'), '5');
    check('lyric_lines=5 saves', await saved(page, srv, (c) => c.regions.music.lyric_lines === 5));
    post = srv.lastPost();
    same('posted lyric_lines is integer 5', post.regions.music.lyric_lines, 5);
    check('other regions keep default lyric_lines 3 after save', post.regions.talk.lyric_lines === 3 && post.regions.npc.lyric_lines === 3 && post.regions.police.lyric_lines === 3);
    same('talk lyric_lines untouched by music edit', srv.state.config.regions.talk.lyric_lines, 3);
    page.click(regionTab(page, 'npc'));
    same('npc hides lyric lines field after a music edit', $('lyricLinesField').hidden, true);
    page.click(regionTab(page, 'music'));
    same('music lyric lines field reads back 5 after switching tabs', $('regionLyricLines').value, '5');

    page.input($('regionLyricLines'), '1');
    check('lyric_lines=1 (lower bound) saves', await saved(page, srv, (c) => c.regions.music.lyric_lines === 1));
    page.input($('regionLyricLines'), '7');
    check('lyric_lines=7 (upper bound) saves', await saved(page, srv, (c) => c.regions.music.lyric_lines === 7));
    same('lyric_lines field shows the upper bound 7', $('regionLyricLines').value, '7');

    let lyricPostsBefore = srv.posts().length;
    page.input($('regionLyricLines'), '8');
    check('lyric_lines=8 is marked invalid', $('regionLyricLines').getAttribute('aria-invalid') === 'true');
    check('lyric_lines=8 shows a range error', $('regionError').hidden === false);
    includes('lyric_lines range error text', $('regionError').textContent, '显示歌词条数需为 1–7 之间的整数');
    await sleep(300);
    same('lyric_lines=8 did not POST', srv.posts().length, lyricPostsBefore);
    same('lyric_lines=8 did not change config', srv.state.config.regions.music.lyric_lines, 7);
    page.blur($('regionLyricLines'));
    await sleep(120);
    same('blur clamps lyric_lines=8 back to 7', $('regionLyricLines').value, '7');
    check('lyric_lines error clears after blur clamp', $('regionError').hidden === true && !$('regionLyricLines').hasAttribute('aria-invalid'));

    page.input($('regionLyricLines'), '0');
    check('lyric_lines=0 is marked invalid', $('regionLyricLines').getAttribute('aria-invalid') === 'true');
    page.blur($('regionLyricLines'));
    check('blur clamps lyric_lines=0 to 1 and saves', await saved(page, srv, (c) => c.regions.music.lyric_lines === 1));
    same('lyric_lines field shows the clamped 1', $('regionLyricLines').value, '1');

    lyricPostsBefore = srv.posts().length;
    page.input($('regionLyricLines'), '3.5');
    check('non-integer lyric_lines is marked invalid', $('regionLyricLines').getAttribute('aria-invalid') === 'true');
    includes('non-integer lyric_lines error text', $('regionError').textContent, '整数');
    await sleep(300);
    same('non-integer lyric_lines did not POST', srv.posts().length, lyricPostsBefore);
    same('non-integer lyric_lines left config at 1', srv.state.config.regions.music.lyric_lines, 1);
    page.blur($('regionLyricLines'));
    check('blur rounds lyric_lines 3.5 to 4 and saves', await saved(page, srv, (c) => c.regions.music.lyric_lines === 4));
    same('lyric_lines field shows the rounded 4', $('regionLyricLines').value, '4');

    page.input($('regionLyricLines'), '');
    check('empty lyric_lines is marked invalid', $('regionLyricLines').getAttribute('aria-invalid') === 'true');
    page.blur($('regionLyricLines'));
    await sleep(100);
    same('empty lyric_lines reverts to current value 4', $('regionLyricLines').value, '4');
    check('empty lyric_lines error clears on blur', $('regionError').hidden === true);

    page.input($('regionLyricLines'), '6');
    check('lyric_lines=6 saves before reset', await saved(page, srv, (c) => c.regions.music.lyric_lines === 6));
    page.click($('resetRegion'));
    check('reset music restores lyric_lines 3 and its other defaults', await saved(page, srv, (c) => JSON.stringify(c.regions.music) === JSON.stringify(DEFAULT_REGIONS.music)));
    same('reset music shows lyric_lines 3', $('regionLyricLines').value, '3');

    srv.state.config.regions.music.lyric_lines = 2;
    check('server-side lyric_lines change syncs to the field', await waitTrue(() => $('regionLyricLines').value === '2', 3500));
    srv.state.config.regions.music.lyric_lines = 99;
    check('out-of-range server lyric_lines clamps to 7', await waitTrue(() => $('regionLyricLines').value === '7', 3500));
    srv.state.config.regions.music.lyric_lines = 0;
    check('server lyric_lines 0 falls back to default 3', await waitTrue(() => $('regionLyricLines').value === '3', 3500));
    check('no jsdom errors in lyric lines flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

    const legacyLyrics = clone(freshState().config);
    for (const key of REGION_KEYS) delete legacyLyrics.regions[key].lyric_lines;
    srv.reset({ config: legacyLyrics });
    page = openPage(srv); $ = page.$; doc = page.doc;
    check('legacy lyric_lines page enabled', await waitEnabled(page));
    page.click(regionTab(page, 'music'));
    same('missing lyric_lines defaults to 3', $('regionLyricLines').value, '3');
    page.input($('regionLyricLines'), '5');
    check('legacy config accepts a new lyric_lines value', await saved(page, srv, (c) => c.regions.music.lyric_lines === 5));
    post = srv.lastPost();
    check('legacy save posts lyric_lines for every region', post.regions.talk.lyric_lines === 3 && post.regions.music.lyric_lines === 5 && post.regions.npc.lyric_lines === 3 && post.regions.police.lyric_lines === 3);
    check('no jsdom errors in legacy lyric lines flow', page.errors.length === 0, page.errors.join(' | '));
    page.close();

  } finally {
    await srv.close();
  }

  console.log('\n========================================');
  console.log('UI settings tests: ' + passed + ' passed, ' + failed + ' failed');
  if (failed) {
    console.log('Failures:');
    for (const f of failures) console.log(' - ' + f);
  }
  process.exit(failed ? 1 : 0);
})().catch((err) => {
  console.error('FATAL', err && err.stack || err);
  process.exit(1);
});
