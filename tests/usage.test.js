// Run: node --test tests/*.test.js
const test = require('node:test');
const assert = require('node:assert');
const U = require('../Resources/usage.js');

const reply = (requests, prompt, cached, completion, uptime = 100) => ({
  uptime_seconds: uptime, total_requests: requests, total_prompt_tokens: prompt,
  total_cached_tokens: cached, total_completion_tokens: completion,
  active_requests: 1, waiting_requests: 0, avg_prefill_tps: 512.25, avg_generation_tps: 89.6,
});
const HOST = 'http://mac.local:8000';
const run = (...replies) => replies.reduce((s, r) => U.track(s, HOST, r), null);
const opened = s => [s.opened.requests, s.opened.prompt, s.opened.cached, s.opened.completion];

test('adds the increases seen since the first reply', () => {
  assert.deepStrictEqual(opened(run(reply(5, 100, 40, 20))), [0, 0, 0, 0]);
  const s = run(reply(5, 100, 40, 20), reply(6, 150, 60, 30, 106), reply(8, 400, 60, 90, 112));
  assert.deepStrictEqual(opened(s), [3, 300, 20, 70]);
});

test('a restart keeps what was added and counts the new values from zero', () => {
  const before = [reply(5, 100, 40, 20), reply(6, 150, 60, 30, 106)];
  assert.deepStrictEqual(opened(run(...before, reply(1, 10, 0, 4, 2))), [2, 60, 20, 14]);
  // a counter that went down says so even without an uptime
  assert.deepStrictEqual(opened(run(...before, reply(1, 900, 0, 4, 200))), [2, 950, 20, 14]);
  // so does the uptime, when every counter has already passed its old value
  assert.deepStrictEqual(opened(run(...before, reply(7, 200, 70, 40, 50))), [8, 250, 90, 50]);
});

test('a reply that is missed loses nothing', () => {
  const gap = run(reply(5, 100, 40, 20), null);
  assert.strictEqual(gap.now, null);
  assert.deepStrictEqual(opened(U.track(gap, HOST, reply(6, 150, 60, 30, 112))), [1, 50, 20, 10]);
});

test('another host starts again', () => {
  const s = run(reply(5, 100, 40, 20), reply(6, 150, 60, 30, 106));
  const other = U.track(s, 'http://other.local:8000', reply(900, 9000, 0, 900));
  assert.deepStrictEqual(opened(other), [0, 0, 0, 0]);
});

test('does not believe odd values', () => {
  const good = reply(1, 2, 3, 4);
  for (const bad of [-1, 1.5, '7', null, true, 1e16, undefined])
    assert.strictEqual(U.read({ ...good, total_prompt_tokens: bad }), null, String(bad));
  for (const bad of [null, 'no', [], {}]) assert.strictEqual(U.read(bad), null);
  const s = U.read({ ...good, avg_generation_tps: 0, avg_prefill_tps: 1e300,
                     active_requests: -2, waiting_requests: 'x', uptime_seconds: -5 });
  assert.deepStrictEqual([s.writing, s.reading, s.active, s.waiting, s.uptime],
                         [null, null, 0, 0, null]);
});

test('words', () => {
  const c = [[0, '0'], [950, '950'], [1000, '1.0K'], [12300, '12.3K'], [999999, '1.0M'],
             [48400000, '48.4M'], [1200000000, '1.2B'], [1e15, '1000.0T']];
  for (const [n, text] of c) assert.strictEqual(U.compact(n), text);
  assert.strictEqual(U.speed(89.6), '89.6 tok/s');
  assert.strictEqual(U.speed(12345.6), '12346 tok/s');
  assert.strictEqual(U.speed(null), '\u2014');
  assert.strictEqual(U.ago(30), 'just now');
  assert.strictEqual(U.ago(300), '5 min ago');
  assert.strictEqual(U.ago(23 * 3600 + 5), '23 h ago');
  assert.strictEqual(U.ago(3 * 86400), '3 d ago');
  assert.strictEqual(U.ago(null), '');
  assert.strictEqual(U.busy(1, 0), 'Working on 1 request');
  assert.strictEqual(U.busy(0, 2), '2 waiting');
  assert.strictEqual(U.busy(3, 2), 'Working on 3 requests \u00b7 2 waiting');
  assert.strictEqual(U.busy(0, 0), '');
});
