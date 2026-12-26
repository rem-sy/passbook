import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createContext, runInContext } from 'node:vm';
import '../public/db-crypto.js';

const source = readFileSync(new URL('../public/app.js', import.meta.url), 'utf8').replace(/\r\n/g, '\n');

function appSection(start, end) {
  const from = source.indexOf(start);
  const to = source.indexOf(end, from + start.length);
  assert.ok(from >= 0 && to > from, 'app source boundaries');
  return source.slice(from, to);
}

test('a stale saved key prompts for recovery and preserves the saved key on cancellation', async () => {
  const attempted = [];
  const prompts = [];
  const keys = [null, 'fixture-incorrect', 'fixture-correct'];
  const storedKey = 'fixture-stale';
  const localStore = {
    getStoredKey: () => storedKey,
    readRawBytes: async () => new Uint8Array([1]),
    async init() {
      attempted.push(this._key);
      if (this._key !== 'fixture-correct') throw new Error('解密失败：密钥错误或文件损坏');
    },
  };
  let migrations = 0;
  const context = createContext({
    detectMode: async () => 'local',
    LocalStore: localStore,
    promptKeyInput: async (err) => {
      prompts.push(err);
      return keys.shift();
    },
    migrateToAutoKey: async () => { migrations++; },
    DbCrypto: { isEncrypted: () => true, hasWebCrypto: () => true },
    $: () => ({ classList: { toggle() {} } }),
    IS_TAURI: true, IS_ANDROID: false, store: null, currentMode: '',
  });
  runInContext(appSection('async function initStore()', '/* ---------------- 密钥输入/展示弹窗'), context);
  await assert.rejects(runInContext('initStore()', context), /需要密钥/);
  assert.deepEqual(attempted, [storedKey]);
  assert.equal(migrations, 0);

  await runInContext('initStore()', context);
  assert.deepEqual(attempted, [storedKey, storedKey, 'fixture-incorrect', 'fixture-correct']);
  assert.equal(prompts.length, 3);
  assert.ok(prompts.every((p) => p.includes('密钥或密码错误')));
  assert.equal(migrations, 1);
});

test('browser database export preserves the encrypted bytes already stored on disk', async () => {
  const crypto = globalThis.DbCrypto;
  const salt = crypto.newSalt();
  const key = await crypto.deriveKey('synthetic-fixture-key', salt);
  const plaintext = new TextEncoder().encode('synthetic vault');
  const ciphertext = await crypto.encryptBytes(plaintext, key, salt);
  const context = createContext({ IS_TAURI: false, Blob });
  const from = source.indexOf('  async exportDb() {', source.indexOf('const LocalStore ='));
  const to = source.indexOf('  async exportJsonToFile()', from);
  const method = runInContext('({' + source.slice(from, to) + '}).exportDb', context);
  const blob = await method.call({
    _readRaw: async () => ciphertext,
    db: { export() { throw new Error('would export plaintext'); } },
  });
  assert.deepEqual(new Uint8Array(await blob.arrayBuffer()), ciphertext);
});

test('canceling native JSON save never falls through to the browser download', async () => {
  const messages = [];
  const context = createContext({
    $: () => ({ addEventListener: (_event, fn) => { context.save = fn; } }),
    store: {
      exportJsonToFile: async () => null,
      exportJson: async () => { throw new Error('fallback generated plaintext'); },
    },
    toast: (msg) => messages.push(msg),
    IS_TAURI: true,
  });
  runInContext(appSection("  $('#btn-export-json').addEventListener", '\n}\n\nfunction downloadBlob'), context);
  await context.save();
  assert.deepEqual(messages, ['已取消导出']);
});

test('Android backup operations use the native backup directory paths', async () => {
  const writes = [], reads = [], deletes = [];
  const context = createContext({
    IS_TAURI: true, IS_ANDROID: true,
    tauriInvoke: async (cmd, args) => {
      if (cmd === 'get_backups_dir') return '/storage/fixture/backups';
      if (cmd === 'delete_file') deletes.push(args.path);
    },
    tauriWriteDb: async (file) => { writes.push(file); },
    tauriReadDb: async (file) => { reads.push(file); return new Uint8Array([42]); },
  });
  runInContext(appSection('const BackupAdapter = {', '/** 执行一次备份'), context);
  await runInContext(`(async () => {
    await BackupAdapter.write('fixture.db', new Uint8Array([42]));
    await BackupAdapter.read('fixture.db');
    await BackupAdapter.remove('fixture.db');
  })()`, context);
  for (const paths of [writes, reads, deletes]) assert.deepEqual(paths, ['/storage/fixture/backups/fixture.db']);
});

test('paste preview works before any file has been selected', () => {
  const fixture = [{ owner: 'Fixture', account: 'fixture@example.invalid' }];
  const previews = [];
  const context = createContext({
    importFileCache: null,
    PassImportText: { parseImportReport: () => ({ rows: fixture, skipped: 1 }) },
    showImportPreview: (...args) => previews.push(args),
  });
  runInContext(appSection('  function previewPaste(', '  pasteField.addEventListener'), context);
  runInContext('previewPaste("Fixture CSV")', context);
  assert.deepEqual(previews, [[fixture, 1]]);
  assert.equal(context.importFileCache, null);
});
