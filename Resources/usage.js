/* usage.js — the client's Usage card: what /api/status says the host has done.
 *
 * Pure functions with no DOM access: the widget loads this as a plain script
 * and tests/usage.test.js loads it under node.
 */
(function (root) {
  'use strict';

  // A counter past this is nonsense rather than a lot of work.
  var MOST = 1e15, FASTEST = 1e6;
  var TOTALS = ['requests', 'prompt', 'cached', 'completion'];
  var NONE = '\u2014';

  function count(v) { return Number.isInteger(v) && v >= 0 && v <= MOST ? v : null; }
  function tps(v) { return typeof v === 'number' && v > 0 && v <= FASTEST ? v : null; }

  /** The fields of a status reply, or null if it does not report its totals. */
  function read(j) {
    if (!j || typeof j !== 'object') return null;
    var s = {
      requests: count(j.total_requests), prompt: count(j.total_prompt_tokens),
      cached: count(j.total_cached_tokens), completion: count(j.total_completion_tokens)
    };
    if (TOTALS.some(function (k) { return s[k] === null; })) return null;
    s.uptime = typeof j.uptime_seconds === 'number' && j.uptime_seconds >= 0 && j.uptime_seconds <= MOST
      ? j.uptime_seconds : null;
    s.active = count(j.active_requests) || 0;
    s.waiting = count(j.waiting_requests) || 0;
    s.reading = tps(j.avg_prefill_tps);
    s.writing = tps(j.avg_generation_tps);
    return s;
  }

  /**
   * The next state after a status reply from the host at `origin` (raw is null
   * if there was none). `opened` adds up the increases seen since the first one.
   */
  function track(prev, origin, raw) {
    var same = !!prev && prev.origin === origin;
    var now = read(raw), last = same ? prev.last : null;
    var opened = same ? prev.opened : { requests: 0, prompt: 0, cached: 0, completion: 0 };
    if (now && last) {
      // counters only go down when the server restarted: then all of them are new
      var restarted = (now.uptime !== null && last.uptime !== null && now.uptime < last.uptime) ||
        TOTALS.some(function (k) { return now[k] < last[k]; });
      var next = {};
      TOTALS.forEach(function (k) { next[k] = opened[k] + now[k] - (restarted ? 0 : last[k]); });
      opened = next;
    }
    return { origin: origin, now: now, last: now || last, opened: opened };
  }

  /** 950, 12.3K, 48.4M, 1.2B */
  function compact(n) {
    if (n < 1000) return String(n);
    var units = ['K', 'M', 'B', 'T'], i = 0;
    n /= 1000;
    while (i < units.length - 1 && Number(n.toFixed(1)) >= 1000) { n /= 1000; i++; }
    return n.toFixed(1) + units[i];
  }

  function speed(v) {
    if (v === null) return NONE;
    return (v < 1000 ? v.toFixed(1) : String(Math.round(v))) + ' tok/s';
  }

  function ago(seconds) {
    if (seconds === null) return '';
    if (seconds < 60) return 'just now';
    if (seconds < 3600) return Math.floor(seconds / 60) + ' min ago';
    if (seconds < 172800) return Math.floor(seconds / 3600) + ' h ago';
    return Math.floor(seconds / 86400) + ' d ago';
  }

  function busy(active, waiting) {
    var parts = [];
    if (active) parts.push('Working on ' + active + (active === 1 ? ' request' : ' requests'));
    if (waiting) parts.push(waiting + ' waiting');
    return parts.join(' \u00b7 ');
  }

  var api = { read: read, track: track, compact: compact, speed: speed, ago: ago, busy: busy };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  root.Usage = api;
})(typeof window !== 'undefined' ? window : globalThis);
