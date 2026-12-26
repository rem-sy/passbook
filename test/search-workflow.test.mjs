import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createContext, runInContext } from 'node:vm';
import '../public/search.js';
import '../public/notes.js';
import '../public/filehub.js';

const S = globalThis.PassSearch, N = globalThis.PassNotes, F = globalThis.PassFiles;
const app = readFileSync(new URL('../public/app.js', import.meta.url), 'utf8');
const extract = (start, end) => {
  const i = app.indexOf(start), j = app.indexOf(end, i);
  assert.ok(i >= 0 && j > i, 'source boundary missing');
  return app.slice(i, j);
};
const setup = (extra = {}) => {
  const els = new Map();
  const el = id => {
    if (!els.has(id)) {
      const classes = new Set();
      els.set(id, { innerHTML: '', textContent: '', classes, classList: {
        add: s => classes.add(s),
        toggle: (s, yes) => yes ? classes.add(s) : classes.delete(s),
      } });
    }
    return els.get(id);
  };
  const ctx = createContext({
    $: el, window: { PassSearch: S, PassFiles: F, PassNotes: N }, PassSearch: S,
    PassNotes: N, PassFiles: F, currentMode: 'local',
    state: { q: '', category: '', noteQ: '', fileQ: '', total: 0, visibleIds: [] },
    toast: e => { throw new Error(e); }, ...extra,
  });
  runInContext(extract('function setSearchEmpty(', "bindVaultSearch('#search'"), ctx);
  return { ctx, el };
};

test('quoted category assignments and direct URLs remain usable search terms', () => {
  assert.deepEqual(S.parseQuery('category:"Team Tools" git').filters, { category: 'team tools' });
  assert.deepEqual(S.parseQuery('category:"Team Tools" git').terms, ['git']);
  assert.deepEqual(S.parseQuery('https://example.test/path').terms, ['https://example.test/path']);
  assert.deepEqual(S.catSplit('constructor,toString,__proto__,constructor'), ['constructor','toString','__proto__']);
  assert.equal(S.catApply('constructor', 'toString', 'add'), 'constructor,toString');
});

test('file body fallback honors category and the other active filters', () => {
  const files = [
    { id: 1, name: 'a.txt', ftext: 'unique-phrase', tags: 'Work' },
    { id: 2, name: 'b.txt', ftext: 'unique-phrase', tags: 'Home' },
  ];
  assert.deepEqual(F.searchFiles(files, 'cat:Work unique-phrase', S).map(r => r.file.id), [1]);
  assert.deepEqual(F.searchFiles(files, 'fav unique-phrase', S), []);
  assert.deepEqual(F.searchFiles(files, 'unique-phrase', S, { content: false }), []);
});

test('local single-word fuzzy search bypasses SQL LIKE and late results cannot overwrite current results', async () => {
  const calls = [], renders = [];
  const pending = [];
  const { ctx, el } = setup({
    store: { list: params => new Promise(resolve => { calls.push(params); pending.push(resolve); }) },
    serverSortKey: () => 'updated', loadSettings: () => ({}), sortChipRender() {},
    renderEntries: items => renders.push(items.map(it => it.id)),
    refreshAttachCounts: () => Promise.resolve(),
  });
  runInContext(extract('let listRefreshSeq = 0;', 'let _attachCounts = {};')+'let _attachCounts = {};', ctx);
  ctx.state.q = 'ghb';
  const old = runInContext('refreshList()', ctx);
  ctx.state.q = 'gthb';
  const current = runInContext('refreshList()', ctx);
  assert.equal(calls[0].q, '');
  assert.equal(calls[1].q, '');
  const entries = [{ id: 1, owner: 'github' }, { id: 2, owner: 'ghb' }];
  pending[1]({ items: entries, total: entries.length });
  await current;
  pending[0]({ items: entries, total: entries.length });
  await old;
  assert.deepEqual(renders, [[1]]);
  assert.equal(ctx.state.visibleIds.length, 1);
  assert.equal(el('#empty-state').classes.has('hidden'), true);
});

test('note and file lookup respect sidebar category together with text', async () => {
  const notes = [
    { id: 1, title: 'budget', tags: 'Work' },
    { id: 2, title: 'budget', tags: 'Home' },
  ];
  const files = [
    { id: 1, name: 'work.txt', ftext: 'budget', tags: 'Work' },
    { id: 2, name: 'home.txt', ftext: 'budget', tags: 'Home' },
  ];
  const { ctx, el } = setup({
    IS_TAURI: true, LocalStore: { notesList: () => notes, filesList: () => files },
    renderNoteCard: n => String(n.id), renderFileCard: f => String(f.id),
  });
  ctx.state.category = 'Work';
  ctx.state.noteQ = ctx.state.fileQ = 'budget';
  runInContext(extract('async function refreshNotesList(', 'function renderNoteCard('), ctx);
  runInContext(extract('async function refreshFilesList(', 'function openFileDetail('), ctx);
  await runInContext('refreshNotesList()', ctx);
  await runInContext('refreshFilesList()', ctx);
  assert.equal(el('#note-list').innerHTML, '1');
  assert.equal(el('#file-list').innerHTML, '1');
  ctx.state.noteQ = ctx.state.fileQ = 'no-match';
  await runInContext('refreshNotesList()', ctx);
  await runInContext('refreshFilesList()', ctx);
  for (const id of ['#note-empty', '#file-empty']) {
    assert.ok(el(id).classes.has('filtered-empty'));
    assert.ok(!el(id).classes.has('hidden'));
  }
});

test('clear controls update search state and restore focus, Escape respects composition', () => {
  const events = new Map(), clicks = new Map();
  const clear = { hidden: true, addEventListener: (e, cb) => clicks.set(e, cb) };
  const input = { value: '', focused: false, parentElement: { querySelector: () => clear },
    addEventListener: (e, cb) => events.set(e, cb), focus() { this.focused = true; } };
  let refreshes = 0;
  const { ctx } = setup({ $: () => input, debounce: cb => cb, refresh: () => refreshes++ });
  runInContext('let listRefreshSeq = 0;' + extract('function bindVaultSearch(', 'function setSearchEmpty(') +
    "bindVaultSearch('#search', 'q', refresh);", ctx);
  input.value = 'budget'; events.get('input')({});
  assert.equal(ctx.state.q, 'budget');
  assert.equal(clear.hidden, false);
  events.get('keydown')({ key: 'Escape', isComposing: true });
  assert.equal(input.value, 'budget');
  clicks.get('click')();
  assert.equal(ctx.state.q, '');
  assert.equal(clear.hidden, true);
  assert.equal(input.focused, true);
  assert.equal(refreshes, 2);
});
