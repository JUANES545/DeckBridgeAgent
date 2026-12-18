// Exercise the actual companion script with a slow request and a hidden window.
const assert = require('node:assert/strict');
const {readFileSync} = require('node:fs');
const vm = require('node:vm');
const html = readFileSync('ui/index.html', 'utf8');
assert.doesNotMatch(html, /<script[^>]+src=/);
const handlers = {};
const timers = new Map();
const requests = [];
const dom = {
  hidden: false,
  getElementById: () => ({}),
  addEventListener: (event, handler) => handlers[event] = handler,
  removeEventListener: event => delete handlers[event],
};
const context = vm.createContext({
  document: dom, window: dom, AbortController,
  setTimeout(fn, delay) { timers.set(fn, delay); return fn; },
  clearTimeout(fn) { timers.delete(fn); },
  fetch(url, {signal}) {
    assert.equal(url, '/api/status');
    return new Promise((resolve, reject) => {
      requests.push(signal);
      signal.addEventListener('abort', () => reject(new Error('aborted')));
    });
  },
});
vm.runInContext(html.match(/<script>([\s\S]*?)<\/script>/)[1], context);
(async () => {
  handlers.visibilitychange();
  assert.equal(requests.length, 1);
  dom.hidden = true;
  handlers.visibilitychange();
  await new Promise(setImmediate);
  assert.equal(requests[0].aborted, true);
  assert.equal(timers.size, 0);
  dom.hidden = false;
  handlers.visibilitychange();
  assert.equal(requests.length, 2);
  handlers.pagehide();
  await new Promise(setImmediate);
  assert.equal(requests[1].aborted, true);
  assert.equal(vm.runInContext('companion.state', context), 'idle');
  assert.equal(timers.size, 0);
  assert.equal(handlers.visibilitychange, undefined);
})();
