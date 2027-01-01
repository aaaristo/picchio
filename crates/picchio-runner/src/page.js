// Runs in a world of its own in each page: it sees the page's elements, but the page can't see or change these functions.
(() => {
  if (globalThis.P) return;
  const norm = s => (s ?? '').replace(/\s+/g, ' ').trim();
  const low = s => norm(s).toLowerCase();
  const SILENT = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD']);
  const MAX_TEXT = 1e6, MAX_LINKS = 10000;
  const blacken = e => { for (const p of ['color', 'background', '-webkit-text-fill-color']) e.style.setProperty(p, 'black', 'important'); };
  const places = new WeakMap(), secret = new Set();
  let hidden = [];

  // also elements inside of open web components
  function* walk(root) {
    for (const e of root.children ?? []) {
      if (SILENT.has(e.tagName)) continue;
      yield e;
      if (e.shadowRoot) yield* walk(e.shadowRoot);
      yield* walk(e);
    }
  }
  const visible = e => {
    if (!e.checkVisibility({ visibilityProperty: true })) return false;
    const r = e.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const byIds = (e, a) => (e.getAttribute(a) ?? '').split(/\s+/).filter(Boolean).map(i => e.getRootNode().getElementById?.(i)?.textContent).join(' ');
  const nameOf = e => norm(byIds(e, 'aria-labelledby')) || norm(e.getAttribute('aria-label')) ||
    (e.tagName === 'INPUT' ? norm(e.value || e.alt || (e.type === 'submit' ? 'Submit' : '')) : '') ||
    norm(e.innerText) || norm([...e.querySelectorAll('img[alt],svg title')].map(i => i.alt ?? i.textContent).join(' ')) || norm(e.title);
  // whoever has exactly this name comes before those that only contain it
  const best = (all, wanted, names) => {
    const w = low(wanted), have = all.map(e => [e, names(e).map(low)]);
    const exact = have.filter(([, n]) => n.includes(w));
    return (exact.length ? exact : have.filter(([, n]) => n.some(x => x.includes(w)))).map(([e]) => e);
  };
  const select = (root, css) => {
    const out = root !== document && root.matches(css) ? [root] : [];
    out.push(...root.querySelectorAll(css));
    if (!out.length) for (const e of walk(root)) if (e.shadowRoot) out.push(...e.shadowRoot.querySelectorAll(css));
    return out;
  };
  const FIELDS = 'input:not([type=hidden],[type=submit],[type=button],[type=reset],[type=image]),textarea,select,[contenteditable=""],[contenteditable=true],[role=textbox],[role=combobox]';
  const BUTTONS = 'button,summary,[role=button],input[type=submit],input[type=button],input[type=reset],input[type=image]';

  // all visible elements that fit; `hiddenToo` is for data in elements that are never shown, such as `meta`
  function find(what, root = document, hiddenToo = false) {
    const [[kind, name]] = Object.entries(what);
    const seen = l => l.filter(visible);
    const some = css => seen([...walk(root)].filter(e => e.matches(css)));
    switch (kind) {
      case 'css': { const l = select(root, name); return hiddenToo ? l : seen(l); }
      case 'button': return best(some(BUTTONS), name, e => [nameOf(e)]);
      case 'link': return best(some('a[href],[role=link]'), name, e => [nameOf(e)]);
      case 'label': return best(some(FIELDS), name, e => [byIds(e, 'aria-labelledby'), e.getAttribute('aria-label') ?? '',
        ...[...e.labels ?? []].map(l => l.innerText.replace(/[\s*:]+$/, '')), e.placeholder ?? ''].filter(n => norm(n)));
      case 'text': {
        const w = low(name), all = [...walk(root)].filter(e => low(e.textContent).includes(w));
        const parents = new Set(all.map(e => e.parentElement));
        return seen(all.filter(e => !parents.has(e)));
      }
    }
    throw new Error('unknown way to find an element');
  }

  // the only element that can be meant, or why there is none yet
  function one(what) {
    let l = find(what);
    // the same link above and below a list
    if (l.length > 1 && l.every(e => e.href && e.href === l[0].href)) l = [l[0]];
    if (!l.length) return { state: 'none' };
    if (l.length > 1) return { state: 'many', count: l.length };
    const e = l[0];
    if (e.matches(':disabled,[aria-disabled=true]')) return { state: 'disabled' };
    return { state: 'ok', e };
  }

  const value = (e, attribute) => {
    if (!attribute) return norm(e.innerText ?? e.textContent) || norm(e.matches('input,textarea,select') && e.type !== 'password' ? e.value : visible(e) ? '' : e.textContent);
    if (['href', 'src', 'action'].includes(attribute) && e.hasAttribute(attribute)) return new URL(e.getAttribute(attribute), document.baseURI).href;
    if (attribute === 'value' && (e.type === 'password' || secret.has(e))) return null;
    return e.getAttribute(attribute);
  };
  const extract = (f, root) => {
    const e = find(f.from, root, true)[0];
    return e ? value(e, f.attribute) || null : null;
  };

  const markdown = max => {
    const SKIP = 'nav,aside,footer,form,button,input,select,textarea,iframe,svg,canvas,video,audio,dialog,[role=navigation],[role=banner],[role=contentinfo],[role=complementary],[role=dialog],[aria-hidden=true]';
    const size = e => low(e.innerText).length;
    const biggest = css => [...document.querySelectorAll(css)].filter(visible).sort((a, b) => size(b) - size(a))[0];
    let root = biggest('article,main,[role=main]');
    if (!root || size(root) < size(document.body) * 0.2) root = document.body;
    const inline = n => {
      if (n.nodeType === 3) return n.data.replace(/\s+/g, ' ');
      if (n.nodeType !== 1 || SILENT.has(n.tagName) || n.matches(SKIP) || !n.checkVisibility()) return '';
      const inner = () => [...(n.shadowRoot ?? n).childNodes].map(inline).join('');
      const wrap = m => { const t = inner(); return t.trim() ? `${m}${t.trim()}${m}` : ''; };
      switch (n.tagName) {
        case 'BR': return '\n';
        case 'IMG': return n.alt ? `![${norm(n.alt)}]` : '';
        case 'B': case 'STRONG': return wrap('**');
        case 'I': case 'EM': return wrap('*');
        case 'CODE': return wrap('`');
        case 'A': { const t = norm(inner()); return t && /^https?:/.test(n.href) ? `[${t}](${n.href})` : t; }
      }
      return inner();
    };
    const out = [];
    let length = 0;
    const put = (t, asIs) => { if (!asIs) t = t.replace(/[ \t]*\n[ \t]*/g, '\n').trim(); if (t) { out.push(t); length += t.length + 2; } };
    const BLOCK = /^(block|flex|grid|table|list-item|flow-root)/;
    const block = n => {
      if (length > max) return;
      let line = '';
      for (const c of (n.shadowRoot ?? n).childNodes) {
        if (c.nodeType !== 1) { line += inline(c); continue; }
        if (SILENT.has(c.tagName) || c.matches(SKIP) || !c.checkVisibility()) continue;
        if (!BLOCK.test(getComputedStyle(c).display) && !c.querySelector('p,div,ul,ol,table,h1,h2,h3')) { line += inline(c); continue; }
        put(line); line = '';
        const h = /^H([1-6])$/.exec(c.tagName);
        if (h) { const t = norm(inline(c)); if (t) put('#'.repeat(+h[1]) + ' ' + t); }
        else if (c.tagName === 'PRE') put('```\n' + c.innerText.replace(/`{3,}/g, '') + '\n```', true);
        else if (c.tagName === 'UL' || c.tagName === 'OL') put(list(c, ''), true);
        else if (c.tagName === 'TABLE') put(table(c));
        else if (c.tagName === 'BLOCKQUOTE') put('> ' + norm(inline(c)));
        else block(c);
      }
      put(line);
    };
    const list = (l, indent) => [...l.children].filter(i => i.tagName === 'LI').map((i, n) => {
      const own = norm([...i.childNodes].filter(c => !/^[UO]L$/.test(c.tagName)).map(inline).join(' '));
      const below = [...i.children].filter(c => /^[UO]L$/.test(c.tagName)).map(c => '\n' + list(c, indent + '  ')).join('');
      return `${indent}${l.tagName === 'OL' ? n + 1 + '.' : '-'} ${own}${below}`;
    }).join('\n');
    const table = t => {
      if (t.querySelector('table')) return norm(inline(t)); // only there for the layout
      const rows = [...t.rows].map(r => '| ' + [...r.cells].map(c => norm(inline(c)).replace(/\|/g, '\\|')).join(' | ') + ' |');
      if (rows.length) rows.splice(1, 0, '|' + ' --- |'.repeat(t.rows[0].cells.length));
      return rows.join('\n');
    };
    block(root);
    const text = out.join('\n\n');
    return text.length > max ? text.slice(0, max) + '…' : text;
  };

  globalThis.P = {
    has: what => find(what).length > 0,
    look: what => { const { state, count } = one(what); return { state, count }; },
    // the same for a frame, which is an element of the page around it: where its content begins
    frame(e) {
      if (!visible(e)) return null;
      const r = e.getBoundingClientRect(), s = getComputedStyle(e);
      return { x: r.x + e.clientLeft + parseFloat(s.paddingLeft), y: r.y + e.clientTop + parseFloat(s.paddingTop) };
    },
    onTop(e, x, y) {
      let top = document.elementFromPoint(x, y);
      while (top?.shadowRoot && top !== e) { const t = top.shadowRoot.elementFromPoint(x, y); if (!t || t === top) break; top = t; }
      return top === e;
    },
    // where to click: only once the element has stopped moving and nothing lies on top of it
    point(what) {
      const o = one(what);
      if (o.state !== 'ok') return o;
      const e = o.e;
      e.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      const r = e.getClientRects()[0] ?? e.getBoundingClientRect(), now = [r.x, r.y, r.width, r.height].join();
      const before = places.get(e);
      places.set(e, now);
      if (before !== now) return { state: 'moving' };
      const x = r.x + r.width / 2, y = r.y + r.height / 2;
      let top = document.elementFromPoint(x, y);
      while (top?.shadowRoot && top !== e) { const t = top.shadowRoot.elementFromPoint(x, y); if (!t || t === top) break; top = t; }
      let inside = false;
      for (let t = top; t; t = t.parentNode ?? t.host) if (t === e) { inside = true; break; }
      if (!inside && ![...e.labels ?? []].some(l => l.contains(top))) return { state: 'covered' };
      // there is one window for each page
      e.closest('a[target],form[target]')?.removeAttribute('target');
      e.form?.removeAttribute('target');
      return { state: 'ok', x, y };
    },
    fill(what, text, isSecret, host = null) {
      if (host !== null && location.hostname !== host) return { state: 'none' };
      const o = one(what);
      if (o.state !== 'ok') return o;
      const e = o.e;
      if (e.readOnly) return { state: 'disabled' };
      // for good, and before it is typed: a picture can show what was drawn a moment ago
      if (isSecret) { secret.add(e); blacken(e); }
      e.focus();
      if (e.isContentEditable) {
        getSelection().selectAllChildren(e);
        document.execCommand('insertText', false, text);
      } else if (e.type === 'checkbox' || e.type === 'radio' || e.type === 'file' || e.tagName === 'SELECT' || !('value' in e)) {
        throw new Error('this field can not be filled with text');
      } else {
        e.value = text;
        e.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'insertText' }));
        e.dispatchEvent(new Event('change', { bubbles: true }));
        if (e.value !== text && !text.includes('\n')) throw new Error('the field does not accept this text');
      }
      return { state: 'ok' };
    },
    choose(what, option) {
      const o = one(what);
      if (o.state !== 'ok') return o;
      if (o.e.tagName !== 'SELECT') throw new Error('this is not a select box');
      const [first] = best([...o.e.options], option, x => [x.label, x.text]);
      if (!first || first.disabled) return { state: 'none' };
      o.e.value = first.value;
      first.selected = true;
      for (const t of ['input', 'change']) o.e.dispatchEvent(new Event(t, { bubbles: true, composed: true }));
      return { state: 'ok' };
    },
    extract: f => extract(f, document),
    items(of, fields, max) {
      const list = find(of), out = [];
      for (const e of list.slice(0, max)) out.push(Object.fromEntries(fields.map(f => [f.name, extract(f, e)])));
      return out;
    },
    text: () => (document.body?.innerText ?? '').slice(0, MAX_TEXT),
    links: () => [...walk(document)].filter(e => e.tagName === 'A' && /^https?:/.test(e.href)).slice(0, MAX_LINKS).map(e => ({ text: nameOf(e), url: e.href })),
    markdown,
    height: () => document.documentElement.scrollHeight,
    down: () => scrollTo({ top: document.documentElement.scrollHeight, behavior: 'instant' }),
    // before a picture is taken: whatever was typed as a secret, and all passwords
    hide() {
      const all = [...walk(document)].filter(e => e.type === 'password' || secret.has(e));
      hidden = all.map(e => [e, e.getAttribute('style')]);
      all.forEach(blacken);
    },
    // true once the changes are drawn; a frame that can't be seen never draws
    drawn: () => new Promise(done => { setTimeout(() => done(false), 1000); requestAnimationFrame(() => requestAnimationFrame(() => done(true))); }),
    show() {
      for (const [e, s] of hidden) s === null ? e.removeAttribute('style') : e.setAttribute('style', s);
      hidden = [];
    },
  };
})()
