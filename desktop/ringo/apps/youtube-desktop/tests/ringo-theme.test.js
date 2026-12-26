const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const ROOT = path.join(__dirname, '..');
const EXT = path.join(ROOT, 'extension');
const RingoTheme = require('../extension/ringo-theme.js');

function makeFakeElement() {
  const props = new Map();
  const attrs = new Map();
  return {
    isConnected: true,
    props,
    attrs,
    style: {
      setProperty(k, v) { props.set(k, v); },
    },
    setAttribute(k, v) { attrs.set(k, v); },
    getAttribute(k) { return attrs.get(k); },
  };
}

test('isSafeCssColor accepts valid hex and rgb/rgba colors and rejects injections', () => {
  for (const good of ['#006971', '#ABCDEF', 'rgb(18, 20, 27)', 'rgba(239, 245, 245, 0.876)', 'rgba(0,0,0,1)']) {
    assert.equal(RingoTheme.isSafeCssColor(good), true, good);
  }
  for (const bad of [
    '',
    '#fff',
    '#12345g',
    'red',
    'url(https://evil.example/x)',
    'rgba(0, 0, 0, 1); background: red',
    'rgb(256, 0, 0)',
    'rgba(0, 0, 0, 1.5)',
    'expression(alert(1))',
    null,
    123,
  ]) {
    assert.equal(RingoTheme.isSafeCssColor(bad), false, String(bad));
  }
});

test('applyTheme sets CSS tokens, glass tint, appearance attribute, and syncs shadow hosts', () => {
  const target = makeFakeElement();
  const shadowHost = makeFakeElement();
  RingoTheme.syncShadowHost(shadowHost);

  const payload = {
    version: 1,
    appearance: 'dark',
    glassTint: 0.73,
    light: {
      accent: '#006971',
      onAccent: '#ffffff',
      cardBg: 'rgba(239, 245, 245, 0.876)',
      badToken: 'url(evil)',
    },
    dark: {
      accent: '#81d4dc',
      onAccent: '#00363b',
      cardBg: 'rgba(26, 33, 33, 0.911)',
    },
  };

  assert.equal(RingoTheme.applyTheme(payload, target), true);
  assert.equal(target.props.get('--ringo-light-accent'), '#006971');
  assert.equal(target.props.get('--ringo-light-on-accent'), '#ffffff');
  assert.equal(target.props.get('--ringo-light-card-bg'), 'rgba(239, 245, 245, 0.876)');
  assert.equal(target.props.get('--ringo-dark-accent'), '#81d4dc');
  assert.equal(target.props.get('--ringo-glass-tint'), '0.73');
  assert.equal(target.getAttribute('data-ringo-appearance'), 'dark');
  assert.equal(target.props.has('--ringo-light-badToken'), false);

  // Syncs registered shadow hosts when documentElement is updated.
  const rootTarget = makeFakeElement();
  const shadowHost2 = makeFakeElement();
  global.document = { documentElement: rootTarget };
  try {
    assert.equal(RingoTheme.applyTheme(payload), true);
    assert.equal(rootTarget.props.get('--ringo-light-accent'), '#006971');
    assert.equal(shadowHost.props.get('--ringo-dark-accent'), '#81d4dc');
    assert.equal(RingoTheme.syncShadowHost(shadowHost2), true);
    assert.equal(shadowHost2.props.get('--ringo-light-accent'), '#006971');
    assert.equal(shadowHost2.getAttribute('data-ringo-appearance'), 'dark');
  } finally {
    delete global.document;
  }

  // Also ensure invalid payloads are ignored cleanly.
  assert.equal(RingoTheme.applyTheme(null, target), false);
  assert.equal(RingoTheme.applyTheme({ version: 2 }, target), false);
});

test('manifest.json and README.md versions match and nativeMessaging + ringo-theme.js are wired', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(EXT, 'manifest.json'), 'utf8'));
  const readme = fs.readFileSync(path.join(ROOT, 'README.md'), 'utf8');

  assert.equal(manifest.version, '1.0.16');
  assert.match(readme, /Version 1\.0\.16/);
  assert.ok(manifest.permissions.includes('nativeMessaging'));

  const ytScript = manifest.content_scripts.find(
    (s) => Array.isArray(s.matches) && s.matches.includes('https://www.youtube.com/*') && s.world !== 'MAIN'
  );
  assert.ok(ytScript);
  assert.equal(ytScript.js[0], 'ringo-theme.js');
  assert.ok(ytScript.js.indexOf('ringo-theme.js') < ytScript.js.indexOf('youtube.js'));

  const gemScript = manifest.content_scripts.find(
    (s) => Array.isArray(s.matches) && s.matches.includes('https://gemini.google.com/*')
  );
  assert.ok(gemScript);
  assert.equal(gemScript.js[0], 'ringo-theme.js');
  assert.ok(gemScript.js.indexOf('ringo-theme.js') < gemScript.js.indexOf('gemini.js'));
});

test('options.html keeps all control IDs and loads ringo-theme.js before options.js', () => {
  const html = fs.readFileSync(path.join(EXT, 'options.html'), 'utf8');
  for (const id of [
    'region',
    'category',
    'autoAudio',
    'autoSummary',
    'youtubeApiKey',
    'save',
    'connect',
    'clearCache',
    'status',
  ]) {
    assert.ok(html.includes(`id="${id}"`), `missing id="${id}" in options.html`);
  }
  const themePos = html.indexOf('src="ringo-theme.js"');
  const optionsPos = html.indexOf('src="options.js"');
  assert.ok(themePos !== -1 && optionsPos !== -1 && themePos < optionsPos);
});

test('youtube.css preserves Ambient Light compatibility guards', () => {
  const css = fs.readFileSync(path.join(EXT, 'youtube.css'), 'utf8');
  assert.match(css, /html:not\(\[data-ambientlight-enabled\]\)/);
  assert.match(css, /#yd-summary#yd-summary#yd-summary#yd-summary/);
  assert.match(css, /#yd-ranking-dialog#yd-ranking-dialog#yd-ranking-dialog#yd-ranking-dialog/);
  assert.match(css, /#yd-guide-tools#yd-guide-tools#yd-guide-tools#yd-guide-tools/);
  assert.match(css, /#yd-mini-tools#yd-mini-tools#yd-mini-tools#yd-mini-tools/);
  assert.match(css, /text-shadow:\s*none\s*!important/);
  assert.match(css, /filter:\s*none\s*!important/);
});
