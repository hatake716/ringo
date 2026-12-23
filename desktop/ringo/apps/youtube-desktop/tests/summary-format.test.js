const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { fromGemini, render, seek } = require('../extension/summary-format.js');
const { doc, el, tags, parseHTML } = require('./helpers/fake-dom.js');

function rendered(text) { const body = el('div'); render(body, text); return body; }
function find(node, predicate) {
  return node.children.flatMap(child => [...(predicate(child) ? [child] : []), ...find(child, predicate)]);
}
const named = (node, name) => find(node, child => child.tagName === name.toUpperCase());
const classed = (node, name) => find(node, child => (child.getAttribute('class') || '').split(' ').includes(name));
const sections = body => body.children.map(section => section.getAttribute('data-kind'));
const seconds = node => classed(node, 'yd-ts').map(chip => Number(chip.getAttribute('data-seconds')));

// Saved by the app before structure was kept: textContent of a response, no line breaks at all.
const FLAT_CACHED = '概要GMOインターネットグループへの不正アクセス問題をめぐり、攻撃者グループのサイトにおいて、利用者のものとされる個人情報が予告通り公開されました。主な要点[00:00] GMOインターネットグループへの不正アクセスに関連し、サイトで個人情報が公開されました。[00:14] サイト側は、GMO側が一切応じなかったため、予告通り公開に踏み切ったと主張しています。[00:32] 公開された情報の真偽については確認されていません。結論本動画は、不正アクセスの被害を伝えています。URL: https://www.youtube.com/watch?v=Viej0d9Osnk対GMO不正アクセス 攻撃側が「予告通り」利用者の個人情報を公開か(2026年10月27日)ANNnewsCH · 4,600 回の視聴 対GMO不正アクセス 攻撃側が「予告通り」利用者の個人情報を公開か(2026年10月27日) で開く';

test('Gemini DOM keeps headings, emphasis, lists and nested structure', () => {
  const hidden = el('p', '非表示'); hidden.hidden = true;
  const answer = el('div', el('h2', '概要'), el('p', 'これは ', el('strong', '重要'), ' な説明です。'),
    el('h3', '主な要点'), el('ul', el('li', '最初', el('ul', el('li', '詳細'))), el('li', '次の点')),
    el('ol', el('li', '一番'), el('li', '二番')), hidden);
  const text = fromGemini(answer);
  assert.match(text, /^## 概要/m);
  assert.match(text, /これは \*\*重要\*\* な説明です/);
  assert.match(text, /- 最初\n  - 詳細\n- 次の点/);
  assert.match(text, /1\. 一番\n2\. 二番/);
  assert.doesNotMatch(text, /非表示/);
  const body = rendered(text);
  assert.deepEqual(tags(body), ['DIV', 'SECTION', 'H3', 'P', 'STRONG', 'SECTION', 'H3', 'UL', 'LI', 'UL', 'LI', 'LI', 'OL', 'LI', 'LI']);
  assert.match(body.textContent, /これは 重要 な説明です/);
});

test('legacy plain text and markdown render without dropping text', () => {
  const body = el('div');
  render(body, '概要\r\n以前の要約です。\r\n\r\n主な要点\r\n- 一つ目\r\n- 二つ目\r\n\r\n結論\r\nそのまま読めます。');
  assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
  assert.deepEqual(body.children.map(section => section.children.map(n => n.tagName)), [['H3', 'P'], ['H3', 'UL'], ['H3', 'P']]);
  assert.equal(body.children[1].children[1].children.length, 2);
  assert.match(body.textContent, /以前の要約です。/);
  render(body, '## 見出し\n\n3. **大切**な点\n4. 次の点');
  assert.equal(body.children[0].children[1].getAttribute('start'), '3');
  assert.deepEqual(tags(body), ['DIV', 'SECTION', 'H3', 'OL', 'LI', 'STRONG', 'LI']);
  assert.equal(body.children[0].getAttribute('data-kind'), 'other');
});

test('model output stays text; replacement clears stale content', () => {
  const body = el('div');
  const unsafe = '<img src=x onerror=alert(1)> [link](javascript:alert(1))';
  render(body, unsafe);
  assert.equal(body.textContent, unsafe);
  assert.deepEqual(tags(body), ['DIV', 'P']);
  render(body, '別の応答');
  assert.equal(body.textContent, '別の応答');
  render(body, '');
  assert.equal(body.children.length, 0);
});

test('literal punctuation survives DOM extraction', () => {
  const answer = el('p', '2 * 3 = 6、名前_a、\\、`記号`');
  const body = el('div'); render(body, fromGemini(answer));
  assert.equal(body.textContent, '2 * 3 = 6、名前_a、\\、`記号`');
});

test('nested lists inside wrappers and table row boundaries survive extraction', () => {
  const answer = el('div',
    el('ul', el('li', '項目', el('div', el('ul', el('li', '入れ子の詳細'))))),
    el('table', el('tbody', el('tr', el('th', '項目'), el('th', '値')),
      el('tr', el('td', '売上'), el('td', '100')), el('tr', el('td', '利益'), el('td', '20')))));
  const text = fromGemini(answer);
  assert.match(text, /- 項目\n  - 入れ子の詳細/);
  assert.match(text, /項目 \| 値\n売上 \| 100\n利益 \| 20/);
  const body = rendered(text);
  assert.ok(body.textContent.includes('入れ子の詳細'));
  assert.ok(body.textContent.includes('売上 | 100'));
});

test('code blocks keep line breaks and indentation', () => {
  const original = 'if ready:\n    print(`ok`)\n    finish()';
  const text = fromGemini(el('pre', original));
  const body = rendered(text);
  assert.deepEqual(tags(body), ['DIV', 'PRE', 'CODE']);
  assert.equal(body.textContent, original);
});

test('long cached plain text becomes paragraphs without changing the text', () => {
  const original = '最初の文章です。'.repeat(25) + '次の文章です。'.repeat(25);
  const body = rendered(original);
  assert.ok(body.children.length > 1);
  assert.equal(body.textContent, original);
  assert.ok(body.children.every(node => node.tagName === 'P'));
});

// Regression: a minimized Gemini window never reveals its blocks, so they stay display:none ("pending")
// and every layout-based visibility check says the whole answer is hidden. Real markup captured from one:
// the first with bold lead-ins as headings, the second (new prompt) with h2 headings, bold titles and
// the hundreds of comment nodes Angular leaves in the page.
for (const [file, times, titles] of [['gemini-hidden-youtube.html', [0, 14, 32, 38, 53, 59], 0], ['gemini-hidden-youtube-headings.html', [0, 13, 31, 37, 52, 58], 6]]) {
  test(`a hidden Gemini window keeps its structure: layout is never consulted (${file})`, () => {
    const root = parseHTML(fs.readFileSync(path.join(__dirname, 'fixtures', file), 'utf8'));
    doc.defaultView = { getComputedStyle() { throw new Error('computed style must not be consulted'); } };
    const connect = node => { node.isConnected = true; node.children.forEach(connect); };
    connect(root);
    try {
      const text = fromGemini(root);
      assert.equal(text.split('\n').filter(line => line.startsWith('- [')).length, 6);
      assert.doesNotMatch(text, /回の視聴|ANNnewsCH|イマーシブ|で開く|gstatic/);
      const body = rendered(text);
      assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
      assert.deepEqual(seconds(body), times);
      assert.equal(named(body, 'li').length, 6);
      assert.ok(named(body, 'li').every(li => li.getAttribute('class') === 'yd-timed'));
      assert.equal(classed(body, 'yd-lead').length, titles);
      assert.doesNotMatch(body.textContent, /youtube\.com|\[|\]|URL|\*/);
    } finally { delete doc.defaultView; }
  });
}

test('only markup, not appearance, drops interface parts and the video card', () => {
  const answer = el('div',
    el('p', '本文です [', el('response-element', el('link-block', el('a', '00:14'))), ']。'),
    el('p', el('button', 'コピー')),
    el('p', el('mat-icon', { 'aria-hidden': 'true' }, 'content_copy')),
    el('div', { class: 'attachment-container youtube' }, el('p', 'カードの題名')));
  assert.equal(fromGemini(answer), '本文です [00:14]。');
});

test('bold lead-ins, the way Gemini writes headings, become sections', () => {
  const answer = el('div',
    el('p', el('b', '概要'), el('span', '\nガソリン車とEVを比較しています。')),
    el('p', el('b', '主な要点')),
    el('ul', el('li', el('p', el('b', '動力源'), el('span', ':'), el('span', ' ガソリン車は燃焼させます。')))),
    el('p', el('b', '結論'), el('span', '\n用途で選ぶのが大切です。')));
  const text = fromGemini(answer);
  assert.equal(text, '**概要**\nガソリン車とEVを比較しています。\n\n**主な要点**\n\n- **動力源**: ガソリン車は燃焼させます。\n\n**結論**\n用途で選ぶのが大切です。');
  const body = rendered(text);
  assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
  assert.equal(named(body, 'p')[0].textContent, 'ガソリン車とEVを比較しています。');
  const [lead] = classed(body, 'yd-lead');
  assert.equal(lead.textContent, '動力源');
  assert.equal(classed(body, 'yd-desc')[0].textContent, 'ガソリン車は燃焼させます。');
});

test('a section name followed by its text on the same line still opens a section', () => {
  const body = rendered('**概要** 本文です。\n\n**結論** 終わりです。\n\n**注意** これは見出しではありません。');
  assert.deepEqual(sections(body), ['overview', 'conclusion']);
  assert.equal(body.children[0].children[1].textContent, '本文です。');
  assert.equal(body.children[1].children.length, 3);
  assert.deepEqual(tags(body.children[1].children[2]), ['P', 'STRONG']);
  assert.equal(body.children[1].children[2].textContent, '注意 これは見出しではありません。');
});

test('a bold sentence is emphasis, and bold without a colon stays inline in an item', () => {
  assert.deepEqual(tags(rendered('**これは大事な文です。**')), ['DIV', 'P', 'STRONG']);
  const item = rendered('- **重要**な点です');
  assert.deepEqual(tags(item), ['DIV', 'UL', 'LI', 'STRONG']);
  assert.equal(classed(item, 'yd-lead').length, 0);
  assert.equal(item.textContent, '重要な点です');
});

test('[mm:ss] becomes a chip; list times move to the front and leave clean text', () => {
  const body = rendered('- 本文です [00:06]。\n- [1:02:03] **見出し**: 説明 [[00:10], [00:20]]。\n\n段落の途中の [00:30] も押せます。');
  const [first, second] = named(body, 'li');
  assert.equal(first.getAttribute('class'), 'yd-timed');
  assert.deepEqual(first.children.map(n => n.tagName), ['BUTTON', 'DIV']);
  assert.equal(first.children[0].textContent, '00:06');
  assert.equal(first.children[1].textContent, '本文です。');
  assert.deepEqual(seconds(second), [3723, 10, 20]);
  assert.equal(classed(second, 'yd-lead')[0].textContent, '見出し');
  assert.equal(classed(second, 'yd-desc')[0].textContent, '説明。');
  assert.deepEqual(classed(second, 'yd-item')[0].children.map(n => n.tagName), ['STRONG', 'SPAN', 'BUTTON', 'BUTTON']);
  assert.deepEqual(seconds(named(body, 'p')[0]), [30]);
  assert.equal(named(body, 'p')[0].textContent, '段落の途中の 00:30 も押せます。');
  const chip = classed(body, 'yd-ts')[0];
  assert.equal(chip.getAttribute('type'), 'button');
  assert.equal(chip.getAttribute('aria-label'), '00:06 から再生');
});

test('time ranges seek to their start; impossible times and code stay plain text', () => {
  const body = rendered('- [00:14 - 00:32] 区間\n- [00:75] 無効\n- [3:5] 桁不足\n\n```\n[00:10]\n```');
  assert.deepEqual(seconds(named(body, 'ul')[0]), [14]);
  assert.equal(classed(body, 'yd-ts')[0].textContent, '00:14–00:32');
  assert.equal(named(body, 'li')[1].textContent, '[00:75] 無効');
  assert.equal(named(body, 'li')[2].textContent, '[3:5] 桁不足');
  assert.equal(named(body, 'code')[0].textContent, '[00:10]');
  assert.equal(seconds(named(body, 'pre')[0]).length, 0);
});

test('the model repeating the video URL adds nothing', () => {
  const body = rendered('URL: https://www.youtube.com/watch?v=aaaaaaaaAAA\n\n## 概要\n\nhttp://www.youtube.com/watch?v=aaaaaaaaAAA\n\n本文です。\n\nhttps://youtu.be/aaaaaaaaAAA');
  assert.deepEqual(tags(body), ['DIV', 'SECTION', 'H3', 'P']);
  assert.equal(body.textContent, '概要本文です。');
});

test('old flat text is rebuilt into sections, timed points and no video card', () => {
  const body = rendered(FLAT_CACHED);
  assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
  assert.deepEqual(body.children.map(section => section.children[0].textContent), ['概要', '主な要点', '結論']);
  assert.equal(named(body, 'li').length, 3);
  assert.deepEqual(seconds(body), [0, 14, 32]);
  assert.equal(body.children[1].children[1].children[0].children[1].textContent, 'GMOインターネットグループへの不正アクセスに関連し、サイトで個人情報が公開されました。');
  assert.equal(body.children[2].children[1].textContent, '本動画は、不正アクセスの被害を伝えています。');
  assert.doesNotMatch(body.textContent, /回の視聴|で開く|youtube\.com|ANNnewsCH/);
});

test('old flat text with trailing times splits after each time', () => {
  const body = rendered('概要GMOに対する不正アクセス事件で、ハッカー集団が声明を発表しました [[00:00], [00:13]]。主な要点ハッカー集団は支払いを要求していました [[00:01]]。これに対しGMO側は応じない方針でした [[00:09]]。声明では個人情報の公開が予告されました [[00:13]]。結論GMO側が応じなかったため公開に踏み切りました [[00:08]]。');
  assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
  assert.deepEqual(named(body, 'li').map(li => li.children[1].textContent), [
    'ハッカー集団は支払いを要求していました。', 'これに対しGMO側は応じない方針でした。', '声明では個人情報の公開が予告されました。']);
  assert.deepEqual(seconds(body.children[1]), [1, 9, 13]);
});

test('flat text without section names, or with the words used mid-sentence, is left alone', () => {
  const plain = '本動画は新製品の解説で、価格や性能の比較が中心です。結論として、買い替えは不要と述べています。概要を理解するには冒頭だけで十分で、詳しい仕様は後半に出てきます。';
  const body = rendered(plain);
  assert.deepEqual(tags(body), ['DIV', 'P']);
  assert.equal(body.textContent, plain);
});

test('seek jumps the page player, but not through an advertisement', () => {
  const played = [];
  const video = { currentTime: 0, duration: 100, play() { played.push(true); return Promise.resolve(); } };
  const player = { classList: { contains: name => name === 'ad-showing' && player.ad } };
  const page = { querySelector: selector => (selector === '#movie_player video' ? video : null), getElementById: () => player };
  assert.equal(seek(page, 42), true);
  assert.equal(video.currentTime, 42);
  assert.equal(played.length, 1);
  seek(page, 102);
  assert.equal(video.currentTime, 100);
  assert.equal(seek(page, 500), false);
  assert.equal(video.currentTime, 100);
  player.ad = true;
  assert.equal(seek(page, 10), false);
  assert.equal(video.currentTime, 100);
  player.ad = false;
  for (const bad of [-1, NaN, Infinity]) assert.equal(seek(page, bad), false);
  assert.equal(seek({ querySelector: () => null, getElementById: () => null }, 5), false);
});

test('list items without a time are never rewritten', () => {
  for (const item of ['次を実行: `touch .env`', '`source ./env.sh`', '-5℃まで下がる', '--verbose オプション', ':wave: 絵文字',
    '条件式 `a != b` を使う', 'Use ! to negate ( like this )', 'C# や .NET 、 ASP .NET Core', '設定は .claude フォルダ内の .gitignore に書く']) {
    const body = rendered('- ' + item);
    assert.equal(named(body, 'li')[0].textContent, item.replace(/`/g, ''), item);
    assert.equal(classed(body, 'yd-ts').length, 0);
  }
  const timed = rendered('- [00:10] **環境設定**: `touch .env` を作成し、.NET 8 を使う');
  assert.equal(classed(timed, 'yd-desc')[0].textContent, 'touch .env を作成し、.NET 8 を使う');
  assert.deepEqual(seconds(timed), [10]);
});

test('only a leading or trailing run of times is the item time; the rest stay in the sentence', () => {
  const body = rendered('- 発言者は [01:20] に登場し、その後 [02:40] に退場します。\n\n- [00:10] 前置き [00:20] 途中 [00:30]。');
  const [inside, both] = named(body, 'li');
  assert.equal(inside.getAttribute('class'), null);
  assert.equal(inside.textContent, '発言者は 01:20 に登場し、その後 02:40 に退場します。');
  assert.deepEqual(seconds(inside), [80, 160]);
  assert.equal(both.getAttribute('class'), 'yd-timed');
  assert.deepEqual(seconds(both), [10, 20, 30]);
  assert.equal(both.children[1].textContent, '前置き 00:20 途中。 00:30');
});

test('times wrapped in bold or parentheses are unwrapped', () => {
  for (const line of ['**[00:14]** 説明', '([00:14]) 説明', '（[00:14]）説明', '*[00:14]* 説明']) {
    const li = named(rendered('- ' + line), 'li')[0];
    assert.equal(li.getAttribute('class'), 'yd-timed', line);
    assert.deepEqual(seconds(li), [14]);
    assert.equal(li.children[1].textContent, '説明', line);
  }
});

test('times inside inline code stay literal', () => {
  const body = rendered('- 配列は `x[00:10]` で指定\n\n段落の `a[1:02]` です');
  assert.equal(classed(body, 'yd-ts').length, 0);
  assert.deepEqual(named(body, 'code').map(code => code.textContent), ['x[00:10]', 'a[1:02]']);
  assert.equal(named(body, 'li')[0].textContent, '配列は x[00:10] で指定');
  assert.equal(rendered('`a\\*b` と `c`').textContent, 'a*b と c');
});

test('a comment node between a bold lead-in and its text keeps the heading line break', () => {
  const answer = el('div', el('p', el('b', '概要'), doc.createComment(''), el('span', '\n本文です。')));
  assert.equal(fromGemini(answer), '**概要**\n本文です。');
});

test('a heading with two bold runs keeps both', () => {
  const heading = rendered('## **A** と **B**').children[0].children[0];
  assert.deepEqual(tags(heading), ['H3', 'STRONG', 'STRONG']);
  assert.equal(heading.textContent, 'A と B');
});

test('where only some points have a time, every row keeps the time column', () => {
  const body = rendered('## 主な要点\n- [00:14] **A**: 説明A\n- 時刻のない項目\n  - 入れ子の詳細\n- [00:32] **B**: 説明B\n\n- 時刻のない\n- 項目だけ\n\n1. [00:05] 一\n2. [00:09] 二');
  const [, mixed, untimed, ordered] = body.children[0].children;
  assert.deepEqual(mixed.children.map(row => row.getAttribute('class')), ['yd-timed', 'yd-timed', 'yd-timed']);
  const row = mixed.children[1];
  assert.deepEqual(row.children.map(n => n.getAttribute('class')), ['yd-ts-gap', 'yd-item']);
  assert.equal(row.children[0].getAttribute('aria-hidden'), 'true');
  assert.equal(row.children[1].children[0].children[0].textContent, '入れ子の詳細');
  assert.equal(row.children[1].children[0].tagName, 'UL');
  assert.deepEqual(untimed.children.map(item => item.getAttribute('class')), [null, null]);
  assert.equal(untimed.children[0].children.length, 0);
  assert.deepEqual(ordered.children.map(item => item.getAttribute('class')), ['yd-timed', 'yd-timed']);
  assert.equal(classed(ordered, 'yd-ts-gap').length, 0);
});

test('old text whose only line breaks are soft breaks is rebuilt like flat text', () => {
  const root = parseHTML(fs.readFileSync(path.join(__dirname, 'fixtures/gemini-hidden-youtube.html'), 'utf8'));
  const body = rendered(root.textContent.trim());
  assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
  assert.equal(named(body, 'li').length, 6);
  assert.doesNotMatch(body.textContent, /回の視聴|で開く|youtube\.com/);
});

test('old text drops the leaked list of times and the video card, even without a second URL', () => {
  const card = 'テスト動画のタイトルですテストCH · 1.8万 回の視聴 テスト動画のタイトルです で開く';
  const flat = '概要この動画はテストです。話題は三つあります。主な要点[00:01] 一つ目の話題です。[00:09] 二つ目の話題です。結論まとめです。';
  for (const tail of ['取得可能なタイムスタンプ[00:00] [00:03] [00:09] URL: https://www.youtube.com/watch?v=aaaaaaaaAAA' + card, card]) {
    const body = rendered(flat + tail);
    assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
    assert.deepEqual(seconds(body), [1, 9]);
    assert.doesNotMatch(body.textContent, /タイムスタンプ|回の視聴|で開く|テストCH|youtube\.com/);
  }
});

test('old text from earlier prompts: other heading names, a preface, and titled points', () => {
  const body = rendered('提供された動画の要約は以下の通りです。1段落のアウトライン本動画では新製品が解説されています。シリーズ最大の更新です。5つの簡潔な要点価格と発売日: 最安は11万円からです [01:10]。デザイン: 薄型で軽くなりました [01:45]。結論魅力的なモデルです。');
  assert.deepEqual(body.children.map(node => node.tagName), ['P', 'SECTION', 'SECTION', 'SECTION']);
  assert.equal(body.children[0].textContent, '提供された動画の要約は以下の通りです。');
  assert.deepEqual(body.children.slice(1).map(section => section.getAttribute('data-kind')), ['overview', 'points', 'conclusion']);
  assert.deepEqual(classed(body, 'yd-lead').map(node => node.textContent), ['価格と発売日', 'デザイン']);
  assert.deepEqual(seconds(body), [70, 105]);
});

test('text that already has structure is left to the line-based parser', () => {
  const text = '概要\nこれは概要です。主な要点という言葉が本文にあります。結論から言うと問題ありません。\n\n- 一つ目 [00:01]\n- 二つ目 [00:02]';
  const body = rendered(text);
  assert.deepEqual(tags(body).filter(tag => tag === 'SECTION'), ['SECTION']);
  assert.equal(named(body, 'li').length, 2);
});

test('old text with bracketed headings and a related-video line is rebuilt', () => {
  const card = 'テスト動画のタイトルですテストCH · 1.8万 回の視聴 テスト動画のタイトルです で開く';
  const body = rendered('【概要】\nこの動画はテストです。話題は三つあります。【5つの簡潔な要点】価格: 安いです [01:10]。デザイン: 薄いです [01:45]。【結論】おすすめです。[22:52]関連動画URL: http://www.youtube.com/watch?v=aaaaaaaaAAA' + card);
  assert.deepEqual(sections(body), ['overview', 'points', 'conclusion']);
  assert.deepEqual(body.children.map(section => section.children[0].textContent), ['概要', '5つの簡潔な要点', '結論']);
  assert.deepEqual(seconds(body.children[1]), [70, 105]);
  assert.doesNotMatch(body.textContent, /関連動画|回の視聴|で開く|youtube\.com|】|【/);
});

// The fake DOM hands back arrays, but a real element's children is an HTMLCollection with no array methods;
// that mistake only showed up in a real browser, so keep it out of the source.
test('array methods are never called straight on a children collection', () => {
  const source = fs.readFileSync(path.join(__dirname, '../extension/summary-format.js'), 'utf8');
  assert.doesNotMatch(source, /\.(?:children|childNodes)\.(?:some|every|filter|map|find|reduce|forEach|slice|flatMap|indexOf|includes)\(/);
});
