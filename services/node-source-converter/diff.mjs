// M2.3 转换器差分样本快照工具。
//
// 输入与期望输出位于 backend-rust/tests/fixtures/converter/diff-*.json。
// 该样本集在 M2.1 契约样本之外扩大协议默认值、raw 数值词法、URI/配置往返、
// 插件和拒绝码边界；Node 参考实现与 Rust 原生实现都必须逐字段匹配快照。
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { convertBatch, VERSION } from './converter.mjs';

const inputUrl = new URL('../../backend-rust/tests/fixtures/converter/diff-input.json', import.meta.url);
const expectedUrl = new URL('../../backend-rust/tests/fixtures/converter/diff-expected.json', import.meta.url);

export function loadDiffInput() {
  return JSON.parse(readFileSync(inputUrl, 'utf8'));
}

export function loadDiffExpected() {
  return JSON.parse(readFileSync(expectedUrl, 'utf8'));
}

function convertChunked(request, chunkSize) {
  const items = request.items;
  assert.ok(Array.isArray(items), 'chunked fixture requires items array');
  const nodes = [];
  const rejected = [];
  let total = 0;
  for (let offset = 0; offset < items.length; offset += chunkSize) {
    const part = convertBatch({ items: items.slice(offset, offset + chunkSize) });
    assert.equal(part.version, VERSION);
    assert.equal(part.nodes.length + part.rejected.length, part.total);
    for (const node of part.nodes) nodes.push({ ...node, index: node.index + total });
    for (const rejection of part.rejected) rejected.push({ ...rejection, index: rejection.index + total });
    total += part.total;
  }
  return { version: VERSION, nodes, rejected, total };
}

export function runDiffCase(entry) {
  let actual;
  try {
    actual = convertBatch(entry.request);
  } catch (error) {
    return { error: String(error.message) };
  }
  if (entry.chunkSize) {
    assert.deepEqual(
      convertChunked(entry.request, entry.chunkSize),
      actual,
      `chunked result differs from single batch for ${entry.id}`,
    );
  }
  return actual;
}

export function buildDiffActual() {
  const input = loadDiffInput();
  assert.equal(input.version, VERSION, 'fixture version must match converter VERSION');
  const cases = {};
  for (const entry of input.cases) {
    assert.equal(cases[entry.id], undefined, `duplicate fixture id: ${entry.id}`);
    cases[entry.id] = runDiffCase(entry);
  }
  return { version: VERSION, cases };
}

function normalize(value) {
  return JSON.parse(JSON.stringify(value));
}

export function checkDiffSnapshot() {
  const actual = normalize(buildDiffActual());
  const expected = loadDiffExpected();
  assert.deepEqual(actual, expected);
  return actual;
}

const invokedDirectly = process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1]);
if (invokedDirectly) {
  const mode = process.argv[2] ?? '--check';
  if (mode === '--write') {
    const actual = buildDiffActual();
    writeFileSync(expectedUrl, JSON.stringify(actual, null, 2) + '\n');
    process.stdout.write(`wrote ${expectedUrl.pathname} (${Object.keys(actual.cases).length} cases)\n`);
  } else if (mode === '--check') {
    checkDiffSnapshot();
    process.stdout.write('diff snapshot matches\n');
  } else {
    process.stderr.write('usage: node diff.mjs [--check|--write]\n');
    process.exitCode = 2;
  }
}