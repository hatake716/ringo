/* A deliberately small, non-HTML interchange format for Gemini summaries. */
(function (root) {
  'use strict';

  const CLOCK = '\\d{1,3}(?::\\d{2}){1,2}';
  const RANGE = `${CLOCK}(?:\\s*[-–—~〜]\\s*${CLOCK})?`;
  // STAMP captures the time; STAMP_PLAIN is for split(), which would otherwise return the capture too.
  const STAMP = `\\[\\s*(${RANGE})\\s*\\]`;
  const STAMP_PLAIN = `\\[\\s*(?:${RANGE})\\s*\\]`;
  const STAMP_AT = new RegExp(STAMP, 'y');
  const STAMP_ALL = new RegExp(STAMP, 'g');
  const STAMP_GROUP = new RegExp(`\\[\\s*((?:${STAMP_PLAIN})(?:\\s*[,、，/／]\\s*(?:${STAMP_PLAIN}))*)\\s*\\]`, 'g');
  const STAMP_BOLD = new RegExp(`(\\*{1,2})\\s*(${STAMP_PLAIN})\\s*\\1`, 'g');
  const STAMP_PAREN = new RegExp(`[(（]\\s*(${STAMP_PLAIN})\\s*[)）]`, 'g');
  // A separator is only ever swallowed between two times, never next to the item's own text.
  const STAMP_LEAD = new RegExp(`^\\s*${STAMP_PLAIN}(?:\\s*[,、，/／]?\\s*${STAMP_PLAIN})*(?:\\s*[:：]|\\s+[-–—](?=\\s))?\\s*`);
  const STAMP_TAIL = new RegExp(`\\s*${STAMP_PLAIN}(?:\\s*[,、，/／]?\\s*${STAMP_PLAIN})*\\s*([。．.！!？?]?)\\s*$`);
  const RANGE_DASH = /\s*[-–—~〜]\s*/;
  const SECTIONS = '概要|要約|主な要点|主なポイント|要点|ポイント|結論|まとめ|タイムスタンプ';
  const CARD = /(\S.{3,150}?)[^·\n]{1,60} · \S+ 回の視聴 \1 で開く\s*$/;
  const SECTION_LINE = new RegExp(`^(?:[■□●◆◇▶▼【]\\s*)?(${SECTIONS})(?:\\s*】)?[：:]?$`);
  const SECTION_LEAD = new RegExp(`^\\*\\*(${SECTIONS})\\*\\*[：:]?\\s+(.+)$`);
  const WATCH = 'https?://(?:www\\.)?youtube\\.com/watch\\?v=[\\w-]{11}';
  const BARE_URL = /^(?:URL[：:]\s*)?https?:\/\/(?:www\.|m\.)?(?:youtube\.com\/watch\?\S+|youtu\.be\/\S+)$/;
  // Gemini leaves unrevealed blocks at display:none while its window is hidden, so only markup says what is content.
  const CHROME = /^(SCRIPT|STYLE|TEMPLATE|BUTTON|SVG|IMG|IFRAME|VIDEO|AUDIO|CANVAS|MAT-ICON|GEM-BUTTON|GEM-ICON|GEM-ICON-BUTTON|ATTRIBUTION-CONTAINER|YOUTUBE-BLOCK)$/i;

  function escapeText(value) {
    return String(value).replace(/\\/g, '\\\\').replace(/([*_`])/g, '\\$1');
  }

  function skipped(node) {
    if (node.nodeType !== 1) return false;
    if (node.hidden || node.getAttribute('aria-hidden') === 'true' || CHROME.test(node.tagName)) return true;
    return /(^|\s)attachment-container(\s|$)/.test(node.getAttribute('class') || '');
  }

  function inlineAll(parent) {
    let out = '';
    let prev = null;
    for (const child of parent.childNodes) {
      let part = inline(child);
      // "**概要**" followed by a line break is the model's own heading line.
      if (prev && /^(STRONG|B)$/.test(prev.tagName) && /^\s*\n/.test(child.textContent || '')) part = '\n' + part.trimStart();
      out += part;
      if (child.nodeType === 1 || (child.nodeType === 3 && child.nodeValue.trim())) prev = child;
    }
    return out;
  }

  function inline(node) {
    if (node.nodeType === 3) return escapeText(node.nodeValue.replace(/\s+/g, ' '));
    if (node.nodeType !== 1 || skipped(node)) return '';
    if (node.tagName === 'BR') return '\n';
    if (/^(UL|OL)$/.test(node.tagName)) return '';
    const contents = inlineAll(node);
    if (!contents.trim()) return contents;
    const leading = contents.match(/^\s*/)[0];
    const trailing = contents.match(/\s*$/)[0];
    if (/^(STRONG|B)$/.test(node.tagName)) return leading + '**' + contents.trim() + '**' + trailing;
    if (/^(EM|I)$/.test(node.tagName)) return leading + '*' + contents.trim() + '*' + trailing;
    if (node.tagName === 'CODE') return leading + '`' + contents.trim() + '`' + trailing;
    return contents;
  }

  function fromGemini(element) {
    if (!element) return '';
    const lines = [];
    const emit = text => { if (text.trim()) lines.push(text.trim(), ''); };
    function list(node, depth) {
      let number = Number(node.getAttribute('start')) || 1;
      for (const child of node.children) {
        if (child.tagName !== 'LI' || skipped(child)) continue;
        const content = inlineAll(child).replace(/\s*\n\s*/g, ' ').trim();
        const prefix = node.tagName === 'OL' ? `${number++}. ` : '- ';
        if (content) lines.push('  '.repeat(depth) + prefix + content);
        function nestedLists(parent) {
          for (const nested of parent.children) {
            if (skipped(nested)) continue;
            if (nested.tagName === 'UL' || nested.tagName === 'OL') list(nested, depth + 1);
            else nestedLists(nested);
          }
        }
        nestedLists(child);
      }
    }
    function table(node) {
      const rows = [];
      function collect(parent) {
        for (const child of parent.children) {
          if (skipped(child)) continue;
          if (child.tagName === 'TR') {
            const cells = Array.from(child.children)
              .filter(cell => /^(TD|TH)$/.test(cell.tagName) && !skipped(cell))
              .map(cell => inline(cell).trim());
            if (cells.length) rows.push(cells.join(' | '));
          } else if (child.tagName !== 'TABLE') collect(child);
        }
      }
      collect(node);
      if (rows.length) emit(rows.join('\n'));
      else emit(inline(node));
    }
    function walk(node) {
      if (node.nodeType === 3) {
        if (node.nodeValue.trim()) emit(escapeText(node.nodeValue.replace(/\s+/g, ' ')));
        return;
      }
      if (node.nodeType !== 1 || skipped(node)) return;
      const tag = node.tagName;
      if (/^H[1-6]$/.test(tag)) { emit('## ' + inline(node).trim()); return; }
      if (tag === 'UL' || tag === 'OL') { list(node, 0); lines.push(''); return; }
      if (tag === 'TABLE') { table(node); return; }
      if (tag === 'PRE') {
        const text = (node.innerText || node.textContent || '').replace(/\r\n?/g, '\n');
        if (text) {
          const longest = Math.max(2, ...Array.from(text.matchAll(/`+/g), match => match[0].length));
          const fence = '`'.repeat(longest + 1);
          emit(fence + '\n' + text + (text.endsWith('\n') ? '' : '\n') + fence);
        }
        return;
      }
      if (tag === 'P' || tag === 'BLOCKQUOTE') { emit(inline(node)); return; }
      const hasBlocks = Array.from(node.children).some(child => /^(H[1-6]|P|UL|OL|DIV|BLOCKQUOTE|PRE|TABLE)$/.test(child.tagName));
      if (hasBlocks) for (const child of node.childNodes) walk(child);
      else emit(inline(node));
    }
    walk(element);
    return lines.join('\n').trim();
  }

  function seconds(clock) {
    const parts = clock.split(':').map(Number);
    const [h, m, s] = parts.length === 3 ? parts : [0, ...parts];
    return s > 59 || (parts.length === 3 && m > 59) ? -1 : h * 3600 + m * 60 + s;
  }

  // A run of times at the start or end of an item becomes the item's own time column; times inside
  // the sentence stay where the model put them. Nothing else in the text is rewritten.
  function takeStamps(value) {
    const stamps = [];
    const lift = (text, pattern, keep) => {
      const hit = text.match(pattern);
      const run = hit ? Array.from(hit[0].matchAll(STAMP_ALL), m => ({ label: m[1].replace(RANGE_DASH, '–'), secs: seconds(m[1].split(RANGE_DASH)[0]) })) : [];
      if (!run.length || run.some(stamp => stamp.secs < 0)) return text;
      stamps.push(...run);
      return text.replace(pattern, keep);
    };
    let text = value.replace(STAMP_BOLD, '$2').replace(STAMP_PAREN, '$1').replace(STAMP_GROUP, '$1');
    text = lift(text, STAMP_LEAD, '');
    text = lift(text, STAMP_TAIL, '$1');
    return { stamps, text: text.trim() };
  }

  function timeChip(doc, label, secs) {
    const chip = doc.createElement('button');
    chip.setAttribute('type', 'button');
    chip.setAttribute('class', 'yd-ts');
    chip.setAttribute('data-seconds', String(secs));
    chip.setAttribute('aria-label', label + ' から再生');
    chip.appendChild(doc.createTextNode(label));
    return chip;
  }

  function sectionKind(title) {
    if (/概要|要約|サマリ|あらまし|アウトライン/.test(title)) return 'overview';
    if (/要点|ポイント|ハイライト|見どころ|タイムライン/.test(title)) return 'points';
    if (/結論|まとめ|総括|所感|感想/.test(title)) return 'conclusion';
    return 'other';
  }

  // Plain text saved before structure was kept has no blank lines or markup (at most a stray soft
  // break). Put back what the prompt asked for: drop the video card and the leaked list of times,
  // split at the section names, split points at their times.
  function repairFlat(text) {
    if (text.length < 80 || /\n\s*\n|^\s*(?:#{1,6}\s|[-*+•]\s|\d+[.)、]\s|`{3})/m.test(text)) return text;
    const dump = text.search(/【?取得可能なタイムスタンプ】?\s*\[\s*\d/);
    const url = new RegExp(`(?:(?:関連動画)?URL[：:]\\s*)?${WATCH}`, 'g');
    let flat = dump > 0 ? text.slice(0, dump) : text;
    // The card is "title channel · views 回の視聴 title で開く"; only the tail is worth testing for it.
    const near = Math.max(0, flat.length - 500);
    if (/ 回の視聴 /.test(flat.slice(near)) && /で開く\s*$/.test(flat)) flat = flat.slice(0, near) + flat.slice(near).replace(CARD, '');
    for (let hit; (hit = url.exec(flat));) {
      const tail = flat.slice(hit.index);
      if (tail.length < 500 && /回の視聴|で開く|views/.test(tail)) { flat = flat.slice(0, hit.index); break; }
    }
    flat = flat.replace(url, '').trim();
    const found = [];
    let from = 0;
    for (const names of ['概要|要約|1段落のアウトライン', '主な要点|主なポイント|5つの簡潔な要点|要点|ポイント', '結論|まとめ']) {
      const head = new RegExp(`(^|[。．！？!?\\]）)」』])\\s*【?(${names})】?(?:[：:]|(?![はがをにでとのもへやてたるかづすし、，,。．]))`, 'g');
      head.lastIndex = from;
      const hit = head.exec(flat);
      if (!hit) continue;
      found.push({ title: hit[2], at: hit.index + hit[1].length, body: hit.index + hit[0].length });
      from = hit.index + hit[0].length;
    }
    if (found.length < 2) return flat;
    const out = [flat.slice(0, found[0].at).trim()];
    found.forEach((head, i) => {
      const body = flat.slice(head.body, i + 1 < found.length ? found[i + 1].at : flat.length).trim();
      out.push('## ' + head.title, sectionKind(head.title) === 'points' ? flatItems(body) : body);
    });
    return out.filter(Boolean).join('\n\n');
  }

  function flatItems(body) {
    const marked = body.replace(STAMP_GROUP, '$1');
    const stamps = marked.match(STAMP_ALL) || [];
    let parts;
    if (stamps.length >= 2 && new RegExp(`(?:^|[。！？!?」』）)])\\s*${STAMP_PLAIN}`).test(marked)) {
      parts = marked.split(new RegExp(`(?<=^|[。！？!?」』）)])\\s*(?=${STAMP_PLAIN})`));
    } else if (stamps.length >= 2) {
      parts = marked.split(new RegExp(`(?<=${STAMP_PLAIN}[。．]?)(?=[^\\s,、，。．\\[])`));
    } else parts = marked.split(/(?<=[。！？])/);
    parts = parts.map(part => part.trim()).filter(Boolean);
    if (parts.length < 2) return body;
    // "価格と発売日: 説明" on every item is the title-and-description layout the prompt asked for.
    const titled = new RegExp(`^((?:${STAMP_PLAIN}\\s*)?)([^:：。、*\\[]{1,24})[:：]\\s*(?=\\S)`);
    const lead = parts.every(part => titled.test(part));
    return parts.map(part => '- ' + (lead ? part.replace(titled, '$1**$2**: ') : part)).join('\n');
  }

  // Append only known elements and text nodes. Model output is never HTML.
  function appendInline(parent, value, doc, depth = 0) {
    let text = '';
    function flush() { if (text) { parent.appendChild(doc.createTextNode(text)); text = ''; } }
    for (let i = 0; i < value.length;) {
      if (value[i] === '\\' && i + 1 < value.length && /[\\*_`]/.test(value[i + 1])) {
        text += value[i + 1]; i += 2; continue;
      }
      if (value[i] === '[') {
        STAMP_AT.lastIndex = i;
        const stamp = STAMP_AT.exec(value);
        const secs = stamp ? seconds(stamp[1].split(RANGE_DASH)[0]) : -1;
        if (secs >= 0) {
          flush();
          parent.appendChild(timeChip(doc, stamp[1].replace(RANGE_DASH, '–'), secs));
          i += stamp[0].length; continue;
        }
      }
      const marker = depth >= 8 ? '' : (value.startsWith('**', i) ? '**' : (value[i] === '*' || value[i] === '`' ? value[i] : ''));
      if (marker) {
        let end = i + marker.length;
        while ((end = value.indexOf(marker, end)) !== -1) {
          let slashes = 0;
          for (let j = end - 1; j >= 0 && value[j] === '\\'; j--) slashes++;
          if (slashes % 2 === 0) break;
          end += marker.length;
        }
        if (end > i + marker.length) {
          flush();
          const el = doc.createElement(marker === '**' ? 'strong' : marker === '*' ? 'em' : 'code');
          const inner = value.slice(i + marker.length, end);
          if (marker === '`') el.appendChild(doc.createTextNode(inner.replace(/\\([\\*_`])/g, '$1')));
          else appendInline(el, inner, doc, depth + 1);
          parent.appendChild(el); i = end + marker.length; continue;
        }
      }
      text += value[i++];
    }
    flush();
  }

  function render(container, text) {
    const doc = container.ownerDocument;
    const fragment = doc.createDocumentFragment();
    const lines = repairFlat(String(text || '').replace(/\r\n?/g, '\n')).split('\n');
    let target = fragment;
    let paragraph = null;
    let lists = [];
    let codeBlock = null;
    const created = [];
    function readableChunks(line) {
      if (line.length < 260 || /[*`]/.test(line)) return [line];
      const chunks = [];
      let start = 0;
      for (let i = 0; i < line.length; i++) {
        if (!/[。！？]/.test(line[i]) || i - start < 140) continue;
        while (i + 1 < line.length && /[」』）】]/.test(line[i + 1])) i++;
        if (i + 1 < line.length) { chunks.push(line.slice(start, i + 1)); start = i + 1; }
      }
      if (!chunks.length) return [line];
      if (start < line.length) chunks.push(line.slice(start));
      return chunks;
    }
    function addParagraph(line) {
      if (!paragraph) { paragraph = doc.createElement('p'); target.appendChild(paragraph); }
      else paragraph.appendChild(doc.createElement('br'));
      appendInline(paragraph, line.replace(STAMP_GROUP, '$1'), doc);
    }
    function headingTitle(line) {
      const hash = line.match(/^\s{0,3}#{1,6}\s+(.+?)\s*#*\s*$/);
      if (hash) return hash[1].replace(/^\*\*([^*]+)\*\*$/, '$1');
      const plain = line.trim().match(SECTION_LINE);
      if (plain) return plain[1];
      const bold = line.trim().match(/^\*\*([^*]{1,30}?)\*\*[：:]?$/);
      return bold && !/[。．.!！?？[]/.test(bold[1]) ? bold[1] : null;
    }
    function openSection(title) {
      paragraph = null; lists = [];
      const section = doc.createElement('section');
      section.setAttribute('class', 'yd-part');
      section.setAttribute('data-kind', sectionKind(title));
      const h = doc.createElement('h3');
      appendInline(h, title, doc);
      section.appendChild(h); fragment.appendChild(section);
      target = section;
    }
    // "**見出し**: 説明" becomes a title line over its description; the time sits in its own column.
    function addItem(list, value) {
      const { stamps, text: body } = takeStamps(value);
      const li = doc.createElement('li');
      let host = li;
      if (stamps.length) {
        li.setAttribute('class', 'yd-timed');
        li.appendChild(timeChip(doc, stamps[0].label, stamps[0].secs));
        host = doc.createElement('div');
        host.setAttribute('class', 'yd-item');
        li.appendChild(host);
      }
      const lead = body.match(/^\*\*([^*]{1,40}?)(?:[：:]\*\*|\*\*\s*[：:])\s*(.+)$/);
      if (lead) {
        const title = doc.createElement('strong');
        title.setAttribute('class', 'yd-lead');
        appendInline(title, lead[1], doc);
        const desc = doc.createElement('span');
        desc.setAttribute('class', 'yd-desc');
        appendInline(desc, lead[2], doc);
        host.appendChild(title); host.appendChild(desc);
      } else appendInline(host, body, doc);
      for (const more of stamps.slice(1)) {
        host.appendChild(doc.createTextNode(' '));
        host.appendChild(timeChip(doc, more.label, more.secs));
      }
      list.appendChild(li);
      return host;
    }
    for (let line of lines) {
      if (codeBlock) {
        if (line.trim() === codeBlock.fence) {
          codeBlock.code.appendChild(doc.createTextNode(codeBlock.lines.join('\n')));
          codeBlock = null;
        } else codeBlock.lines.push(line);
        continue;
      }
      const fence = line.match(/^\s{0,3}(`{3,})(?:[A-Za-z0-9_+.-]+)?\s*$/);
      if (fence) {
        paragraph = null; lists = [];
        const pre = doc.createElement('pre');
        const code = doc.createElement('code');
        pre.appendChild(code); target.appendChild(pre);
        codeBlock = { fence: fence[1], code, lines: [] };
        continue;
      }
      if (!line.trim()) { paragraph = null; lists = []; continue; }
      if (BARE_URL.test(line.trim())) continue;
      const title = headingTitle(line);
      if (title !== null) { openSection(title); continue; }
      const lead = line.trim().match(SECTION_LEAD);
      if (lead) { openSection(lead[1]); line = lead[2]; }
      const item = line.match(/^(\s*)([-*+•]|\d+[.)、])\s+(.+)$/);
      if (item) {
        paragraph = null;
        const indent = item[1].replace(/\t/g, '  ').length;
        const kind = /^\d/.test(item[2]) ? 'ol' : 'ul';
        while (lists.length && lists[lists.length - 1].indent > indent) lists.pop();
        if (lists.length && lists[lists.length - 1].indent === indent && lists[lists.length - 1].kind !== kind) lists.pop();
        if (!lists.length || lists[lists.length - 1].indent < indent) {
          const list = doc.createElement(kind);
          created.push(list);
          if (kind === 'ol') {
            const start = parseInt(item[2], 10);
            if (start > 1) list.setAttribute('start', String(start));
          }
          const parent = lists.length && lists[lists.length - 1].lastItem;
          (parent || target).appendChild(list);
          lists.push({ indent, kind, list, lastItem: null });
        }
        const current = lists[lists.length - 1];
        current.lastItem = addItem(current.list, item[3]);
        continue;
      }
      lists = [];
      const chunks = readableChunks(line);
      for (const chunk of chunks) {
        if (chunks.length > 1) paragraph = null;
        addParagraph(chunk);
      }
    }
    if (codeBlock) codeBlock.code.appendChild(doc.createTextNode(codeBlock.lines.join('\n')));
    // Where some points have a time and some do not, every row keeps the time column so the text lines up.
    for (const list of created) {
      const rows = Array.from(list.children);
      const timed = row => row.getAttribute('class') === 'yd-timed';
      if (!rows.some(timed) || rows.every(timed)) continue;
      for (const row of rows.filter(row => !timed(row))) {
        const gap = doc.createElement('span');
        gap.setAttribute('class', 'yd-ts-gap');
        gap.setAttribute('aria-hidden', 'true');
        const host = doc.createElement('div');
        host.setAttribute('class', 'yd-item');
        for (const child of Array.from(row.childNodes)) host.appendChild(child);
        row.setAttribute('class', 'yd-timed');
        row.replaceChildren(gap, host);
      }
    }
    container.replaceChildren(fragment);
  }

  // Jump the page's own player to a time shown in a summary.
  function seek(doc, secs) {
    const video = doc.querySelector('#movie_player video') || doc.querySelector('video');
    const player = doc.getElementById('movie_player');
    if (!video || !Number.isFinite(secs) || secs < 0) return false;
    if (player && player.classList && player.classList.contains('ad-showing')) return false;
    if (Number.isFinite(video.duration) && secs > video.duration + 3) return false;
    video.currentTime = Number.isFinite(video.duration) ? Math.min(secs, video.duration) : secs;
    const played = video.play();
    if (played && typeof played.catch === 'function') played.catch(() => {});
    return true;
  }

  const api = { fromGemini, render, seek };
  root.YDSummaryFormat = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(globalThis);
