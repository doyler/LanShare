// Syntax highlighting for the editor (#131). A small hand-written tokenizer,
// no library. It only ever *reads* the textarea: the colours are drawn by an
// overlay that sits on top of it, so the bytes that get saved never change.
//
// Like app.js, it builds the DOM from text nodes and spans with class names
// (styled in style.css) and never touches innerHTML: the CSP allows no inline
// style, and file contents must not become markup.

'use strict';

// ------------------------------------------------------------ tokenizer

const words = (s) => `\\b(?:${s.split(' ').join('|')})\\b`;
const NUM = '\\b0[xXbBoO][\\da-fA-F_]+\\b|\\b\\d[\\d_]*(?:\\.[\\d_]+)?(?:[eE][+-]?\\d+)?\\b';
const DQ = '"(?:[^"\\\\]|\\\\.)*"?';
const SQ = "'(?:[^'\\\\]|\\\\.)*'?";

/** Token classes (all `tok-` in the CSS): k keyword, s string, c comment,
 *  n number, p property/heading, t type or literal. */
const LANGS = {
  json: {
    rules: [
      ['p', `"(?:[^"\\\\]|\\\\.)*"(?=\\s*:)`],
      ['s', DQ],
      ['n', '-?\\d+(?:\\.\\d+)?(?:[eE][+-]?\\d+)?'],
      ['k', words('true false null')],
    ],
  },
  py: {
    rules: [
      ['c', '#.*'],
      ['s', '"""', 'pyd'],
      ['s', "'''", 'pys'],
      ['s', DQ],
      ['s', SQ],
      ['t', '@[\\w.]+'],
      ['k', words('and as assert async await break class continue def del elif else except finally for from '
        + 'global if import in is lambda nonlocal not or pass raise return try while with yield match case')],
      ['t', words('True False None self cls')],
      ['n', NUM],
    ],
    multi: {
      pyd: { close: '"""', esc: true, cls: 's' },
      pys: { close: "'''", esc: true, cls: 's' },
    },
  },
  js: {
    rules: [
      ['c', '//.*'],
      ['c', '/\\*', 'jsc'],
      ['s', '`', 'jst'],
      ['s', DQ],
      ['s', SQ],
      ['k', words('async await break case catch class const continue debugger default delete do else enum export '
        + 'extends finally for function if implements import in instanceof interface let new of return static '
        + 'super switch throw try type typeof var void while with yield from as readonly private public '
        + 'protected abstract declare namespace')],
      ['t', words('true false null undefined NaN Infinity this')],
      ['n', NUM],
    ],
    multi: {
      jsc: { close: '*/', esc: false, cls: 'c' },
      jst: { close: '`', esc: true, cls: 's' },
    },
  },
  rs: {
    rules: [
      ['c', '//.*'],
      ['c', '/\\*', 'rsc'],
      ['s', DQ],
      ['s', "'(?:\\\\.|[^'\\\\])'"],
      ['t', "'[a-zA-Z_]\\w*"],
      ['p', '#!?\\[[^\\]]*\\]'],
      ['p', '\\b[a-z_]\\w*!(?=[(\\[{])'],
      ['k', words('as async await break const continue crate dyn else enum extern fn for if impl in let loop '
        + 'match mod move mut pub ref return self static struct super trait type unsafe use where while')],
      ['t', words('true false Self bool char str String Vec Option Result Box Some None Ok Err '
        + 'i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize f32 f64')],
      ['n', NUM],
    ],
    multi: { rsc: { close: '*/', esc: false, cls: 'c' } },
  },
  sh: {
    rules: [
      ['c', '^#!.*'],
      ['c', '(?:^|\\s)#.*'],
      ['t', '\\$(?:\\w+|\\{[^}]*\\}|[#?$!@*0-9])'],
      ['s', DQ],
      ['s', "'[^']*'?"],
      ['k', words('if then else elif fi for while until do done case esac in function select return exit break '
        + 'continue local export readonly declare unset shift set source alias')],
      ['n', '\\b\\d+\\b'],
    ],
  },
  yaml: {
    rules: [
      ['c', '(?:^|\\s)#.*'],
      ['k', '^(?:---|\\.\\.\\.)'],
      ['s', DQ],
      ['s', SQ],
      ['t', '[&*][\\w-]+'],
      ['k', '[|>][-+]?\\s*$'],
      ['t', '\\b(?:true|false|null|yes|no|on|off)\\b'],
      ['n', NUM],
    ],
    lead: /^(\s*(?:-\s+)*)("[^"]*"|'[^']*'|[^\s#'"?:&*|>-][^#:]*?|-[^\s#:][^#:]*?)(?=:(?:\s|$))/,
  },
  toml: {
    rules: [
      ['c', '#.*'],
      ['s', '"""', 'tmd'],
      ['s', "'''", 'tms'],
      ['s', DQ],
      ['s', "'[^']*'?"],
      ['n', '\\d{4}-\\d\\d-\\d\\d(?:[T ]\\d\\d:\\d\\d(?::\\d\\d(?:\\.\\d+)?)?(?:Z|[+-]\\d\\d:\\d\\d)?)?'],
      ['t', words('true false inf nan')],
      ['n', NUM],
    ],
    multi: {
      tmd: { close: '"""', esc: true, cls: 's' },
      tms: { close: "'''", esc: false, cls: 's' },
    },
    lead: /^(\s*)(\[\[?[^\]]+\]\]?(?=\s*(?:#|$))|(?:[\w.-]+|"[^"]*"|'[^']*')(?=\s*=))/,
  },
  md: {
    rules: [
      ['s', '`[^`]*`?'],
      ['k', '\\*\\*[^*]+\\*\\*|__[^_]+__'],
      ['t', '\\*[^*\\s][^*]*\\*|\\b_[^_\\s][^_]*_\\b'],
      ['n', '!?\\[[^\\]]*\\](?:\\([^)]*\\))?'],
    ],
    lead: /^(\s{0,3})(#{1,6}(?:\s.*)?$)/,
    leadCls: 'p',
  },
};

// The longest line that is tokenized; the rest of a longer line stays plain.
const MAX_TOKENIZED = 2000;

for (const lang of Object.values(LANGS)) {
  lang.re = new RegExp(lang.rules.map(([, src]) => `(${src})`).join('|'), 'g');
  lang.hasState = !!lang.multi;
}
LANGS.md.hasState = true; // fenced code blocks

const FENCE = /^\s*(?:```|~~~)/;
const MD_LEAD = [
  [/^\s*>+\s?/, 'c'],
  [/^\s*(?:[-*+]|\d+[.)])\s/, 'k'],
  [/^\s*(?:[-*_]\s*){3,}$/, 'c'],
];

const EXT_LANG = {
  md: 'md', markdown: 'md', json: 'json', yaml: 'yaml', yml: 'yaml', toml: 'toml', py: 'py',
  js: 'js', mjs: 'js', jsx: 'js', ts: 'js', tsx: 'js', rs: 'rs', sh: 'sh', bash: 'sh', zsh: 'sh',
};

/** The highlighter for a file extension (lower case, no dot), or null: plain text. */
export const langOf = (ext) => EXT_LANG[ext] ?? null;

/** Index just past the closing delimiter at or after `from`, or -1. */
function findClose(line, from, close, esc) {
  for (let i = from; i < line.length;) {
    if (esc && line[i] === '\\') i += 2;
    else if (line.startsWith(close, i)) return i + close.length;
    else i++;
  }
  return -1;
}

/**
 * One line → its end state. `state` is null, or the id of a construct that
 * runs over several lines (a Python docstring, a block comment, a code fence).
 * Tokens (`[class, text]`, in order, joining back to exactly `line`) are
 * pushed to `out` unless that is null: scanning for the state alone is cheaper.
 */
export function tokenizeLine(langName, line, state, out) {
  const lang = LANGS[langName];
  const push = out ? (cls, text) => { if (text) out.push([cls, text]); } : () => {};
  if (langName === 'md') {
    if (state === 'fence' || FENCE.test(line)) {
      push('s', line);
      return state === 'fence' ? (FENCE.test(line) ? null : 'fence') : 'fence';
    }
  }
  let pos = 0;
  let plainFrom = 0;
  const flush = (to) => { push('', line.slice(plainFrom, to)); };
  if (state) {
    const m = lang.multi[state];
    const end = findClose(line, 0, m.close, m.esc);
    if (end < 0) {
      push(m.cls, line);
      return state;
    }
    push(m.cls, line.slice(0, end));
    pos = plainFrom = end;
    state = null;
  } else if (lang.lead) {
    const m = lang.lead.exec(line);
    if (m) {
      push('', m[1]);
      push(lang.leadCls ?? 'p', m[2]);
      pos = plainFrom = m[0].length;
      if (langName === 'md') return state; // a heading takes the whole line
    } else if (langName === 'md') {
      for (const [re, cls] of MD_LEAD) {
        const lead = re.exec(line);
        if (lead) {
          push(cls, lead[0]);
          pos = plainFrom = lead[0].length;
          break;
        }
      }
    }
  }
  const limit = Math.min(line.length, MAX_TOKENIZED);
  const re = lang.re;
  re.lastIndex = pos;
  while (pos < limit) {
    const m = re.exec(line);
    if (!m || m.index >= limit) break;
    let k = 1;
    while (m[k] === undefined) k++;
    const [cls, , open] = lang.rules[k - 1];
    const start = m.index;
    let end = start + m[0].length;
    if (end === start) { // an empty match (never meant): step over it
      re.lastIndex = start + 1;
      continue;
    }
    let tokCls = cls;
    if (open) {
      const c = lang.multi[open];
      const close = findClose(line, end, c.close, c.esc);
      tokCls = c.cls;
      if (close < 0) end = line.length;
      else end = close;
      if (close < 0) state = open;
    }
    flush(start);
    push(tokCls, line.slice(start, end));
    plainFrom = end;
    if (state) break;
    re.lastIndex = end;
    pos = end;
  }
  flush(line.length);
  return state;
}

// ------------------------------------------------------------ overlay

// With wrapped lines a line's height depends on the width, so only the whole
// text can be drawn; above this size that is too slow, and it stays plain.
const WRAP_MAX_CHARS = 256 * 1024;
// A checkpoint of the multi-line state every this many lines.
const CHECKPOINT = 256;

/** Length of the common start of two strings. */
function commonPrefix(a, b) {
  const n = Math.min(a.length, b.length);
  let i = 0;
  while (i + 4096 <= n && a.startsWith(b.slice(i, i + 4096), i)) i += 4096;
  while (i < n && a.charCodeAt(i) === b.charCodeAt(i)) i++;
  return i;
}

/**
 * Colours the text of `ta` in `inner`, a block laid over it that has the same
 * font and padding. Without wrapping, only the lines in (or near) view are
 * drawn, so a 2 MiB file costs no more than a small one.
 *
 * `body` gets the class `hl` while the overlay is in use (the textarea then
 * hides its own text). Call `refresh()` after setting `ta.value` by script.
 */
export function createHighlighter(ta, body, inner) {
  let lang = null;
  let wrap = false;
  let prev = null; // the text the line list was made from
  let lines = [];
  let checkpoints = [];
  let win = null; // the lines in the DOM: { first, last }
  let lh = 19.5;
  let padTop = 10;
  let padSide = 24;

  const measure = () => {
    const cs = getComputedStyle(ta);
    const fs = parseFloat(cs.fontSize);
    const raw = parseFloat(cs.lineHeight); // a bare number (1.5) while the dialog is hidden
    lh = raw > 5 ? raw : fs * 1.5;
    padTop = parseFloat(cs.paddingTop) || 0;
    padSide = (parseFloat(cs.paddingLeft) || 0) + (parseFloat(cs.paddingRight) || 0);
  };

  /** The multi-line state at the start of `line`. */
  function stateAt(line) {
    if (!LANGS[lang].hasState) return null;
    let k = checkpoints.length - 1;
    while (checkpoints[k].line > line) k--;
    let { line: l, offset, state } = checkpoints[k];
    for (; l < line; l++) {
      state = tokenizeLine(lang, lines[l], state, null);
      offset += lines[l].length + 1;
      if ((l + 1) % CHECKPOINT === 0 && checkpoints[checkpoints.length - 1].line < l + 1) {
        checkpoints.push({ line: l + 1, offset, state });
      }
    }
    return state;
  }

  function draw(first, last) {
    let state = stateAt(first);
    const frag = document.createDocumentFragment();
    for (let i = first; i <= last; i++) {
      const toks = [];
      state = tokenizeLine(lang, lines[i], state, toks);
      for (const [cls, text] of toks) {
        if (!cls) frag.append(text);
        else {
          const s = document.createElement('span');
          s.className = `tok-${cls}`;
          s.textContent = text;
          frag.append(s);
        }
      }
      if (i < last) frag.append('\n');
    }
    inner.replaceChildren(frag);
    win = { first, last };
  }

  /** Redraw what changed. `edited`: the text may have changed (a scroll alone never reads it). */
  function update(edited = true) {
    if (!lang) return;
    const text = edited ? ta.value : prev;
    if (text !== prev) {
      // Only checkpoints after the first edited character go stale; with none, don't look.
      const keep = prev === null || checkpoints.length === 1 ? 0 : commonPrefix(prev, text);
      while (checkpoints.length > 1 && checkpoints[checkpoints.length - 1].offset > keep) checkpoints.pop();
      prev = text;
      lines = text.split('\n');
      win = null;
    }
    if (wrap && text.length > WRAP_MAX_CHARS) {
      body.classList.remove('hl');
      if (win || inner.firstChild) inner.replaceChildren();
      win = null;
      return;
    }
    body.classList.add('hl');
    const st = ta.scrollTop;
    let first = 0;
    if (wrap) {
      inner.style.width = `${Math.max(0, ta.clientWidth - padSide)}px`;
      if (!win) draw(0, lines.length - 1);
    } else {
      inner.style.width = '';
      const top = Math.floor(Math.max(0, st - padTop) / lh);
      const bottom = top + Math.ceil(ta.clientHeight / lh) + 1;
      const more = win && win.last < lines.length - 1; // lines below the window, not yet drawn
      if (!win || top < win.first || (more && bottom > win.last)) {
        const span = bottom - top;
        draw(Math.max(0, top - span), Math.min(lines.length - 1, bottom + span * 2));
      }
      first = win.first;
    }
    const x = wrap ? 0 : ta.scrollLeft;
    inner.style.transform = `translate(${-x}px, ${first * lh - st}px)`;
  }

  ta.addEventListener('input', () => update());
  ta.addEventListener('scroll', () => update(false));
  const resized = () => {
    measure();
    win = null;
    update(false);
  };
  if (typeof ResizeObserver === 'function') new ResizeObserver(resized).observe(ta);

  const api = {
    /** Highlight as `name` (see `langOf`), or null for plain text. */
    setLang(name) {
      lang = name;
      prev = null;
      win = null;
      checkpoints = [{ line: 0, offset: 0, state: null }];
      inner.replaceChildren();
      body.classList.remove('hl');
      if (lang) {
        measure();
        update();
      }
    },
    setWrap(on) {
      wrap = on;
      win = null;
      body.classList.toggle('wrap', on);
      update(false);
    },
    /** The text or the scroll position changed by script. */
    refresh: () => update(),
    clear: () => api.setLang(null),
  };
  return api;
}
