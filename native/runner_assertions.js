async function runAssertions(initial) {
  let retire = () => {};
  let cases;
  let unsupported;
  try {
    if (initial.suite === true) cases = [];
    const values = new Map(Object.entries(initial.environment));
    const lines = [];
    const tasks = new Set();
    const timers = new Map();
    const failure = Promise.withResolvers();
    let nextTimer = 0;
    let active = true;
    let asyncFailure;
    let assertions = 0;
    const fail = (error) => {
      if (asyncFailure) return;
      asyncFailure = { error };
      failure.resolve();
    };
    const track = (task) => {
      const settled = task.then(
        () => tasks.delete(settled),
        (error) => {
          tasks.delete(settled);
          fail(error);
        },
      );
      tasks.add(settled);
      return task;
    };
    const clearTimer = (id) => {
      if (typeof id === 'string') {
        const numeric = Number(id);
        if (String(numeric) !== id) return;
        id = numeric;
      }
      const timer = timers.get(id);
      if (!timer) return;
      timers.delete(id);
      timer.clear(timer.handle);
      timer.done?.resolve();
    };
    retire = () => {
      active = false;
      for (const id of timers.keys()) clearTimer(id);
    };
    const schedule = (kind, callback, delay, args) => {
      if (!active || asyncFailure) throw new Error('Runner script has ended');
      if (typeof callback !== 'function') {
        throw Object.assign(new TypeError('Timer callback must be a function'), { code: 'ERR_INVALID_ARG_TYPE' });
      }
      const repeat = kind === 'interval';
      const number = kind === 'immediate' ? 0 : +delay;
      if (!active || asyncFailure) throw new Error('Runner script has ended');
      if (timers.size >= 1000 || tasks.size >= 1000) throw new Error('Runner timer limit exceeded');
      const milliseconds = number >= 1 && number <= 2147483647 ? Math.trunc(number) : 1;
      const id = ++nextTimer;
      const done = repeat ? undefined : Promise.withResolvers();
      if (done) track(done.promise);
      const fire = () => {
        if (!active || asyncFailure || !timers.has(id)) return;
        if (!repeat) timers.delete(id);
        if (repeat && tasks.size >= 1000) {
          fail(new Error('Runner timer limit exceeded'));
          return;
        }
        const task = Promise.resolve().then(() => {
          if (active && !asyncFailure) return callback(...args);
        });
        if (done) task.then(done.resolve, done.reject);
        else track(task);
      };
      let handle, clear;
      if (kind === 'immediate') {
        handle = nativeImmediate(fire);
        clear = nativeClearImmediate;
      } else if (repeat) {
        handle = nativeInterval(fire, milliseconds);
        clear = nativeClearInterval;
      } else {
        handle = nativeTimeout(fire, milliseconds);
        clear = nativeClearTimeout;
      }
      timers.set(id, { handle, clear, repeat, done });
      return id;
    };
    globalThis.setTimeout = (fn, ms = 0, ...args) => schedule('timeout', fn, ms, args);
    globalThis.setInterval = (fn, ms = 0, ...args) => schedule('interval', fn, ms, args);
    globalThis.setImmediate = (fn, ...args) => schedule('immediate', fn, 0, args);
    globalThis.clearTimeout = clearTimer;
    globalThis.clearInterval = clearTimer;
    globalThis.clearImmediate = clearTimer;
    const assert = (condition, message = 'Assertion failed') => {
      if (!condition) throw new Error(String(message).slice(0, 500));
      assertions += 1;
    };
    assert.equal = (actual, expected, message = 'Values differ') => {
      assert(isDeepStrictEqual(actual, expected), message);
    };
    assert.deepEqual = assert.equal;
    assert.notDeepEqual = (actual, expected, message = 'Values are deeply equal') => {
      assert(!isDeepStrictEqual(actual, expected), message);
    };
    assert.notEqual = assert.notDeepEqual;
    assert.strictEqual = (actual, expected, message = 'Values are not strictly equal') => {
      assert(actual === expected, message);
    };
    assert.notStrictEqual = (actual, expected, message = 'Values are strictly equal') => {
      assert(actual !== expected, message);
    };
    const matches = (value, pattern) => {
      if (typeof value !== 'string' || !(pattern instanceof RegExp)) {
        throw new Error('match expects a string and regular expression');
      }
      return new RegExp(pattern.source, pattern.flags).test(value);
    };
    assert.match = (value, pattern, message = 'String does not match the pattern') => {
      assert(matches(value, pattern), message);
    };
    assert.isTrue = (value, message = 'Expected true') => assert(value === true, message);
    assert.isFalse = (value, message = 'Expected false') => assert(value === false, message);
    assert.isNull = (value, message = 'Expected null') => assert(value === null, message);
    assert.isUndefined = (value, message = 'Expected undefined') => assert(value === undefined, message);
    const typeOf = (value) => value === null ? 'null'
      : Array.isArray(value) ? 'array'
        : Object.prototype.toString.call(value).slice(8, -1).toLowerCase();
    const includes = (actual, expected, compare) => {
      if (typeof actual === 'string') return typeof expected === 'string' && actual.includes(expected);
      if (Array.isArray(actual)) return actual.some((item) => compare(item, expected));
      if (typeOf(actual) === 'object' && typeOf(expected) === 'object') {
        return Object.keys(expected).every((key) => Object.hasOwn(actual, key) && compare(actual[key], expected[key]));
      }
      return false;
    };
    assert.include = (actual, expected, message = 'Value does not include the expected item') => {
      assert(includes(actual, expected, (a, b) => a === b), message);
    };
    assert.lengthOf = (actual, length, message = 'Value has a different length') => {
      assert(Number.isSafeInteger(length) && length >= 0 && actual?.length === length, message);
    };
    const isEmpty = (value) => {
      if (typeof value === 'string' || Array.isArray(value) || ArrayBuffer.isView(value) && 'length' in value) {
        return value.length === 0;
      }
      if (value instanceof Map || value instanceof Set) return value.size === 0;
      if (value !== null && typeof value === 'object') return Object.keys(value).length === 0;
      throw new TypeError('empty expects text or a collection');
    };
    const thrown = (callback, expected, pattern) => {
      if (typeof callback !== 'function') throw new TypeError('throw expects a function');
      if (typeof expected === 'string' || expected instanceof RegExp) {
        pattern = expected;
        expected = undefined;
      }
      if (expected != null && typeof expected !== 'function' && !(expected instanceof Error)) {
        throw new TypeError('throw expects an error type, error instance or message matcher');
      }
      if (pattern != null && typeof pattern !== 'string' && !(pattern instanceof RegExp)) {
        throw new TypeError('throw message matcher must be text or a regular expression');
      }
      try {
        callback();
      } catch (error) {
        const typeMatches = expected == null || (typeof expected === 'function' ? error instanceof expected : error === expected);
        let messageMatches = true;
        if (pattern != null) {
          const message = String(error?.message ?? error);
          messageMatches = typeof pattern === 'string' ? message.includes(pattern) : matches(message, pattern);
        }
        return { error, detected: true, matches: typeMatches && messageMatches };
      }
      return { error: undefined, detected: false, matches: false };
    };
    const expect = (actual, message, negate = false, deep = false) => {
      const check = (condition) => assert(negate ? !condition : condition, message);
      const compare = deep ? isDeepStrictEqual : (a, b) => a === b;
      const verifyNumber = (expected) => {
        if (typeof actual !== 'number' || typeof expected !== 'number' || Number.isNaN(actual) || Number.isNaN(expected)) {
          throw new Error('Numeric assertions require numbers');
        }
      };
      const chain = {
        get to() { return chain; },
        get be() { return chain; },
        get been() { return chain; },
        get is() { return chain; },
        get that() { return chain; },
        get have() { return chain; },
        get and() { return chain; },
        get with() { return chain; },
        get which() { return chain; },
        get not() { return expect(actual, message, !negate, deep); },
        get deep() { return expect(actual, message, negate, true); },
        equal(expected) { check(compare(actual, expected)); return chain; },
        eql(expected) { check(isDeepStrictEqual(actual, expected)); return chain; },
        include(expected) { check(includes(actual, expected, compare)); return chain; },
        match(pattern) { check(matches(actual, pattern)); return chain; },
        throw(expected, pattern) {
          const result = thrown(actual, expected, pattern);
          check(result.matches);
          return result.detected ? expect(result.error, message, negate, deep) : chain;
        },
        throws(expected, pattern) { return chain.throw(expected, pattern); },
        a(type) {
          if (typeof type !== 'string') throw new Error('Type assertion expects a name');
          check(typeOf(actual) === type.toLowerCase());
          return chain;
        },
        an(type) { return chain.a(type); },
        lengthOf(length) {
          if (!Number.isSafeInteger(length) || length < 0) throw new Error('Length must be a nonnegative integer');
          check(actual != null && actual.length === length);
          return chain;
        },
        above(expected) { verifyNumber(expected); check(actual > expected); return chain; },
        greaterThan(expected) { return chain.above(expected); },
        least(expected) { verifyNumber(expected); check(actual >= expected); return chain; },
        below(expected) { verifyNumber(expected); check(actual < expected); return chain; },
        lessThan(expected) { return chain.below(expected); },
        most(expected) { verifyNumber(expected); check(actual <= expected); return chain; },
        within(minimum, maximum) {
          verifyNumber(minimum);
          verifyNumber(maximum);
          check(actual >= minimum && actual <= maximum);
          return chain;
        },
        property(key, ...values) {
          const found = actual != null && Object.hasOwn(actual, key);
          check(found && (!values.length || compare(actual[key], values[0])));
          return expect(found ? actual[key] : undefined, message, negate, deep);
        },
        get empty() { check(isEmpty(actual)); return chain; },
        get exist() { check(actual != null); return chain; },
        get null() { check(actual === null); return chain; },
        get undefined() { check(actual === undefined); return chain; },
        get ok() { check(Boolean(actual)); return chain; },
        get true() { check(actual === true); return chain; },
        get false() { check(actual === false); return chain; },
      };
      return Object.freeze(chain);
    };
    const unavailable = (capability) => () => {
      unsupported ??= capability;
      throw new Error('Runner assertions do not support ' + capability);
    };
    const rejectRequest = unavailable('script network requests');
    const rejectMutation = unavailable('environment mutation');
    const readOnlyValues = (values) => Object.freeze({
      get(key) { return values.get(String(key)); },
      has(key) { return values.has(String(key)); },
      set: rejectMutation,
      unset: rejectMutation,
      clear: rejectMutation,
    });
    const env = readOnlyValues(values);
    const legacyResponse = (response) => {
      const [code, ...reason] = response.status.split(' ');
      const headers = Object.create(null);
      for (const line of response.headers.split('\n')) {
        const split = line.indexOf(':');
        if (split > 0) headers[line.slice(0, split).trim().toLowerCase()] = line.slice(split + 1).trim();
      }
      return {
        status: Number(code),
        statusText: reason.join(' '),
        headers: Object.keys(headers).length ? headers : [],
        data: response.binary && response.body.startsWith('Base64:\n')
          ? decodeBase64(response.body.slice(8))
          : response.body,
        responseTime: response.elapsed_ms,
      };
    };
    const log = (...parts) => {
      if (lines.length < 100) lines.push(parts.map((part) => String(part).slice(0, 500)).join(' ').slice(0, 2000).toWellFormed());
    };
    const sleep = (milliseconds) => {
      if (!Number.isInteger(milliseconds) || milliseconds < 0 || milliseconds > 5000) {
        throw new Error('sleep expects an integer from 0 to 5000 milliseconds');
      }
      return new Promise((resolve) => schedule('timeout', resolve, milliseconds, []));
    };
    const postmanResponse = (raw) => {
      const response = legacyResponse(raw);
      const headers = Object.freeze({
        get(name) { return response.headers[String(name).toLowerCase()]; },
        has(name) { return Object.hasOwn(response.headers, String(name).toLowerCase()); },
      });
      const have = Object.freeze({
        status(expected) {
          assert.equal(typeof expected === 'number' ? response.status : response.statusText, expected, 'Unexpected response status');
        },
        header(name, value) {
          assert(headers.has(name), 'Missing response header');
          if (value !== undefined) assert.equal(headers.get(name), value, 'Unexpected response header');
        },
      });
      return Object.freeze({
        code: response.status,
        status: response.statusText,
        responseTime: response.responseTime,
        headers,
        text: () => response.data,
        json: () => JSON.parse(response.data),
        to: Object.freeze({ have }),
      });
    };
    const recorded = initial.recorded ? postmanResponse(initial.recorded) : null;
    const data = new Map(Object.entries(initial.data ?? {}));
    const pm = Object.freeze({
      environment: env,
      variables: env,
      iterationData: readOnlyValues(data),
      expect,
      get response() {
        if (!recorded) throw new Error('Choose Run with response to share a recorded response');
        return recorded;
      },
      sendRequest: rejectRequest,
      test(name, callback) {
        if (typeof name !== 'string' || typeof callback !== 'function') throw new Error('pm.test expects a name and function');
        if (tasks.size >= 1000) throw new Error('Runner test limit exceeded');
        const label = name.slice(0, 200).toWellFormed();
        const outcome = { name: label };
        if (cases?.length >= 50) throw new Error('Runner supports up to 50 named tests per response');
        if (cases) cases.push(outcome);
        const passed = () => {
          if (cases) outcome.passed = true;
          else log('PASS', label);
        };
        const failed = (error) => {
          if (cases) outcome.passed = false;
          else throw new Error(label + ' · ' + String(error?.message ?? error).slice(0, 500));
        };
        let result;
        try {
          result = callback.length
            ? new Promise((resolve, reject) => {
                const pending = callback((error) => error ? reject(error) : resolve());
                if (pending?.then) Promise.resolve(pending).catch(reject);
              })
            : callback();
        } catch (error) {
          return failed(error);
        }
        if (result?.then) return track(Promise.resolve(result).then(passed, failed));
        passed();
      },
    });
    const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
    const script = new AsyncFunction('assert', 'env', 'sendRequest', 'sleep', 'log', 'insomnia', 'expect', 'require', 'pm', 'fetch', `"use strict";\nreturn (async () => {\n${initial.script}\n})();`);
    if (initial.validateOnly === true) {
      retire();
      return { type: 'done', validated: true };
    }
    const insomnia = Object.freeze({
      send: rejectRequest,
      sendRequest: rejectRequest,
      setActiveRequestId: unavailable('active request changes'),
      clearActiveRequest: unavailable('active request changes'),
    });
    await Promise.race([
      script(assert, env, rejectRequest, sleep, log, insomnia, expect, unavailable('module loading'), pm, rejectRequest),
      failure.promise,
    ]);
    for (;;) {
      while (!asyncFailure && tasks.size) {
        await Promise.race([Promise.allSettled(tasks), failure.promise]);
      }
      if (asyncFailure) throw asyncFailure.error;
      if (unsupported) throw new Error('Unsupported assertion capability');
      if ([...timers.values()].some((timer) => timer.repeat)) throw new Error('Clear Runner intervals before completing the script');
      // Give the runtime a turn to report detached promise rejections before publishing success.
      await new Promise((resolve) => nativeTimeout(resolve, 0));
      if (!asyncFailure && !tasks.size && !timers.size) break;
    }
    retire();
    return { type: 'done', assertions, lines, cases: cases?.filter((outcome) => outcome.passed !== undefined) };
  } catch (error) {
    retire();
    let message;
    try {
      message = String(error?.message ?? error).slice(0, 1000).toWellFormed();
    } catch {
      message = 'Runner script failed';
    }
    return { type: 'failure', error: message, unsupported, cases: cases?.filter((outcome) => outcome.passed !== undefined) };
  }
}
