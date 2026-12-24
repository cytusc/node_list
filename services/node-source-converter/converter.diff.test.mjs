import test from 'node:test';
import assert from 'node:assert/strict';
import { VERSION } from './converter.mjs';
import { checkDiffSnapshot } from './diff.mjs';

test('converter diff snapshot matches frozen reference outputs', () => {
  const actual = checkDiffSnapshot();
  assert.equal(actual.version, VERSION);
  const ids = Object.keys(actual.cases);
  assert.ok(ids.length >= 180, `expanded differential coverage present (${ids.length})`);
  for (const required of [
    'extra_cfg_http_port_float',
    'extra_cfg_http_port_exp',
    'cfg_ss_v2ray',
    'extra2_cfg_vless_reality_nofp',
    'extra2_uri_vmess_http',
    'chunked_mixed',
  ]) {
    assert.ok(ids.includes(required), `fixture case missing: ${required}`);
  }
});