// A small DOM stand-in: node tests run without a browser, and the extraction code must not depend on layout.
class TextNode {
  constructor(value, doc) { this.nodeType = 3; this.nodeValue = value; this.ownerDocument = doc; }
  get textContent() { return this.nodeValue; }
}
class Comment {
  constructor(value, doc) { this.nodeType = 8; this.nodeValue = value; this.ownerDocument = doc; }
  get textContent() { return ''; }
}
class Element {
  constructor(name, doc) {
    this.nodeType = 1; this.tagName = name.toUpperCase(); this.ownerDocument = doc;
    this.childNodes = []; this.attributes = {}; this.hidden = false; this.isConnected = false;
  }
  appendChild(node) {
    if (node.nodeType === 11) this.childNodes.push(...node.childNodes);
    else this.childNodes.push(node);
    return node;
  }
  replaceChildren(...nodes) { this.childNodes = []; for (const node of nodes) this.appendChild(node); }
  setAttribute(name, value) { this.attributes[name] = String(value); if (name === 'hidden') this.hidden = true; }
  getAttribute(name) { return this.attributes[name] ?? null; }
  get children() { return this.childNodes.filter(node => node.nodeType === 1); }
  get textContent() { return this.childNodes.map(node => node.textContent).join(''); }
}
const doc = {
  createElement: name => new Element(name, doc),
  createTextNode: text => new TextNode(text, doc),
  createComment: text => new Comment(text, doc),
  createDocumentFragment: () => ({ nodeType: 11, childNodes: [], appendChild(node) { this.childNodes.push(node); return node; } }),
};

const VOID = new Set(['img', 'br', 'link', 'input', 'hr', 'meta']);
const ENTITIES = { '&amp;': '&', '&lt;': '<', '&gt;': '>', '&quot;': '"', '&#39;': "'" };
const decode = value => value.replace(/&(amp|lt|gt|quot|#39);/g, match => ENTITIES[match]);

// Parses one element of markup into the fake DOM. Comments stay as nodes: Angular fills the page with them.
function parseHTML(html) {
  const root = doc.createElement('div');
  const stack = [root];
  const token = /<!--[\s\S]*?-->|<\/([a-zA-Z][\w-]*)\s*>|<([a-zA-Z][\w-]*)((?:\s+[^\s=>/]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?)*)\s*(\/?)>|([^<]+)/g;
  for (let match; (match = token.exec(html));) {
    const top = stack[stack.length - 1];
    if (match[0].startsWith('<!--')) top.appendChild(new Comment(match[0].slice(4, -3), doc));
    else if (match[5] !== undefined) top.appendChild(new TextNode(decode(match[5]), doc));
    else if (match[1]) {
      for (let i = stack.length - 1; i > 0; i--) if (stack[i].tagName === match[1].toUpperCase()) { stack.length = i; break; }
    } else if (match[2]) {
      const el = doc.createElement(match[2]);
      for (const attr of match[3].matchAll(/([^\s=>/]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) {
        el.setAttribute(attr[1], decode(attr[2] ?? attr[3] ?? attr[4] ?? ''));
      }
      top.appendChild(el);
      if (!VOID.has(match[2].toLowerCase()) && !match[4]) stack.push(el);
    }
  }
  return root.children[0];
}

// Elements built in code: el('p', 'text', el('b', 'bold')) or el('div', { class: 'x' }, ...children).
function el(name, ...children) {
  const node = doc.createElement(name);
  if (children[0] && typeof children[0] === 'object' && children[0].nodeType === undefined) {
    for (const [key, value] of Object.entries(children.shift())) node.setAttribute(key, value);
  }
  for (const child of children) node.appendChild(typeof child === 'string' ? doc.createTextNode(child) : child);
  return node;
}

function tags(node) { return [node.tagName, ...node.children.flatMap(tags)]; }

module.exports = { doc, el, tags, parseHTML };
