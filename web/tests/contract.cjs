const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const os = require('node:os');
const { execFileSync } = require('node:child_process');
const temporary = fs.mkdtempSync(path.join(os.tmpdir(), 'ultron-web-contract-'));
let normalizeQueryResult;
try {
  execFileSync(process.execPath, [path.resolve('node_modules/typescript/bin/tsc'),
    'src/api/normalize.ts', 'src/api/types.ts', '--target', 'ES2022',
    '--module', 'commonjs', '--outDir', temporary, '--skipLibCheck'], { stdio: 'inherit' });
  ({ normalizeQueryResult } = require(path.join(temporary, 'normalize.js')));
} finally {
  fs.rmSync(temporary, { recursive: true, force: true });
}

const answer = {
  answer: 'Sources report 10 and 12 items.',
  citations: [{ title: 'Source A', url: 'https://a.test', snippet: '10 items', source: 'fixture', score: 1 }],
  evidence: [{ id: 'e1', url: 'https://a.test', title: 'Source A', source: 'fixture', excerpt: '10 items', start: 0, end: 8, score: 1 }],
  comparisons: [{ left_id: 'e1', right_id: 'e2', left_url: 'https://a.test', right_url: 'https://b.test', relation: 'numeric_difference', note: 'Different values', left_value: 10, right_value: 12, unit: 'items', time_context: null }],
  engines_used: ['fixture'], engines_failed: [], sub_queries: ['items'], elapsed_ms: 7,
};
const expected = normalizeQueryResult(answer).answer;
assert.equal(expected.text, answer.answer);
assert.equal(expected.citations[0].url, 'https://a.test');
assert.equal(expected.evidence[0].id, 'e1');
assert.equal(expected.comparisons[0].relation, 'numeric_difference');
assert.equal(expected.comparisons[0].leftValue, 10);

const nested = { ...answer, text: answer.answer };
delete nested.answer;
for (const payload of [{ answer: nested }, { result: nested }, { data: { answer: nested } }]) {
  assert.deepEqual(normalizeQueryResult(payload).answer, expected, 'nested answers must preserve supporting fields');
}
const recalled = normalizeQueryResult({ hits: [{ id: 7, title: 'Stored page', body: 'Stored text', snippet: 'Stored', kind: 'web', source: 'fixture', url: 'https://a.test', created_at: 123, origin_query: 'items', score: 0.5 }] }, true);
assert.equal(recalled.answer, null);
assert.equal(recalled.offline, true);
assert.equal(recalled.hits[0].originQuery, 'items');
assert.equal(recalled.hits[0].body, 'Stored text');
const corpusPayload = { hits: [{ id: 7, title: 'Stored page', body: 'Stored text', origin_query: 'items' }], offline: true };
for (const wrapper of [{ data: corpusPayload }, { result: corpusPayload }]) {
  assert.deepEqual(normalizeQueryResult(wrapper), normalizeQueryResult(corpusPayload), 'wrapped recall must preserve hits and offline state');
}
console.log('PASS: populated flat/nested answers, evidence comparisons and recall normalization');
