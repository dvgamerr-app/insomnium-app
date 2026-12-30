import encoding from 'k6/encoding';
import { SharedArray } from 'k6/data';

const samples = new SharedArray('assertions', () => {
  const initial = input();
  if (!initial.batch) return [initial];
  return initial.batch.map(sample => ({
    ...sample, suite: true, script: initial.script,
  }));
});
export const options = {
  scenarios: { assertions: { executor: 'per-vu-iterations', vus: samples.length, iterations: 1 } },
};
const nativeTimeout = setTimeout;
const nativeInterval = setInterval;
const nativeClearTimeout = clearTimeout;
const nativeClearInterval = clearInterval;
const nativeImmediate = fn => nativeTimeout(fn, 0);
const nativeClearImmediate = clearTimeout;
const decodeBase64 = value => encoding.b64decode(value, 'std', 's');
function isDeepStrictEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object'
      || Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
  if (a instanceof Date) return a.getTime() === b.getTime();
  if (a instanceof RegExp) return a.toString() === b.toString();
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length &&
    keys.every(k => Object.hasOwn(b, k) && isDeepStrictEqual(a[k], b[k]));
}
export default async function () {
  const sample = samples[__VU - 1];
  const emit = console.log.bind(console);
  const ignore = () => {};
  globalThis.console = Object.freeze({ log: ignore, info: ignore, debug: ignore, warn: ignore, error: ignore });
  const result = await runAssertions(sample);
  if (sample.suite) {
    delete result.lines;
    delete result.error;
  }
  emit('INSOMNIUM_RESULT ' + JSON.stringify({index: __VU - 1, result}));
}
export function handleSummary() { return {}; }
