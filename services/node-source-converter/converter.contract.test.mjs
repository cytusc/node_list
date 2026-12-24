import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { VERSION } from './converter.mjs';
import { checkSnapshot, loadExpected, loadInput } from './contract.mjs';

const cli = fileURLToPath(new URL('./converter.mjs', import.meta.url));

test('converter contract snapshot matches frozen reference outputs', () => {
  const actual = checkSnapshot();
  assert.equal(actual.version, VERSION);
  const ids = Object.keys(actual.cases);
  assert.ok(ids.includes('rejections'), 'rejection matrix present');
  assert.ok(ids.includes('cross_chunk_duplicates'), 'chunk boundary case present');
});

test('CLI converts stdin JSON and returns the same batch contract', () => {
  const entry = loadInput().cases.find(item => item.id === 'vless_uri_spellings');
  const result = spawnSync(process.execPath, [cli], {
    input: JSON.stringify(entry.request),
    encoding: 'utf8',
  });
  assert.equal(result.status, 0);
  assert.equal(result.stderr, '');
  assert.deepEqual(JSON.parse(result.stdout), loadExpected().cases[entry.id]);
});

test('CLI reports conversion-failed without echoing input on invalid or oversized requests', () => {
  for (const stdin of ['{', JSON.stringify({ items: Array(20001).fill({}) }), JSON.stringify({ text: 123 })]) {
    const result = spawnSync(process.execPath, [cli], { input: stdin, encoding: 'utf8' });
    assert.equal(result.status, 1);
    assert.equal(result.stdout, '');
    assert.equal(result.stderr, 'conversion-failed\n');
  }
});