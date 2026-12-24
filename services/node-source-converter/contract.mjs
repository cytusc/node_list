// M2.1 转换器契约快照工具。
//
// 输入与期望输出放在 backend-rust/tests/fixtures/converter/ 下，供 Node 参考实现
// 自检，也供后续 Rust 重写实现做逐字段对拍。期望输出只能通过 --write 有意更新，
// 更新前必须确认身份（fingerprint/canonical）变化的原因与迁移方案。
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { convertBatch, VERSION } from './converter.mjs';

const inputUrl = new URL('../../backend-rust/tests/fixtures/converter/contract-input.json', import.meta.url);
const expectedUrl = new URL('../../backend-rust/tests/fixtures/converter/contract-expected.json', import.meta.url);

export function loadInput() {
  return JSON.parse(readFileSync(inputUrl, 'utf8'));
}

export function loadExpected() {
  return JSON.parse(readFileSync(expectedUrl, 'utf8'));
}

// 与 backend-rust/src/ingestion/convert.rs 的 split_request/merge 行为一致：
// 每块独立调用参考实现，合并时按累计 total 重排 index。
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

export function runCase(entry) {
  const actual = convertBatch(entry.request);
  if (entry.chunkSize) {
    assert.deepEqual(
      convertChunked(entry.request, entry.chunkSize),
      actual,
      `chunked result differs from single batch for ${entry.id}`,
    );
  }
  return actual;
}

function checkConstraints(input) {
  for (const constraint of input.constraints ?? []) {
    if (constraint.kind === 'items-limit') {
      const request = { items: Array(constraint.count).fill({}) };
      assert.throws(() => convertBatch(request), new RegExp(constraint.expectedError), constraint.id);
      continue;
    }
    throw new Error(`unknown constraint kind: ${constraint.kind}`);
  }
}

export function buildActual() {
  const input = loadInput();
  assert.equal(input.version, VERSION, 'fixture version must match converter VERSION');
  checkConstraints(input);
  const cases = {};
  for (const entry of input.cases) {
    assert.equal(cases[entry.id], undefined, `duplicate fixture id: ${entry.id}`);
    cases[entry.id] = runCase(entry);
  }
  return { version: VERSION, cases };
}

export function serialize(value) {
  return JSON.stringify(value, null, 2) + '\n';
}

// 线上传输的是 JSON 文本：JS 对象里值为 undefined 的字段会被 JSON.stringify 丢弃
// （Sub-Store produce 会写入 undefined 占位），Rust 只观察到 JSON 序列化后的形态。
export function normalize(value) {
  return JSON.parse(JSON.stringify(value));
}

export function checkSnapshot() {
  const actual = normalize(buildActual());
  const expected = loadExpected();
  assert.deepEqual(actual, expected);
  return actual;
}

const invokedDirectly = process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1]);
if (invokedDirectly) {
  const mode = process.argv[2] ?? '--check';
  if (mode === '--write') {
    const actual = buildActual();
    writeFileSync(expectedUrl, serialize(actual));
    process.stdout.write(`wrote ${expectedUrl.pathname} (${Object.keys(actual.cases).length} cases)\n`);
  } else if (mode === '--check') {
    checkSnapshot();
    process.stdout.write('contract snapshot matches\n');
  } else {
    process.stderr.write('usage: node contract.mjs [--check|--write]\n');
    process.exitCode = 2;
  }
}