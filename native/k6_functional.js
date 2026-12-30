import http from 'k6/http';
import encoding from 'k6/encoding';
import { check } from 'k6';

export const options = {
  scenarios: { functional: { executor: 'per-vu-iterations', vus: 1, iterations: 1, maxDuration: '24h' } },
  systemTags: ['check', 'expected_response'],
};

export default function () {
  for (let i = 0; i < 11000; i++) {
    const command = http.post(control, null, { redirects: 0, timeout: '6m' });
    if (command.status !== 200) return;
    const { request, expected, native } = command.json();
    const result = { code: native };
    if (request) {
      const r = http.request(request.method, request.url, request.body, {
        headers: request.headers, responseType: 'binary', jar: new http.CookieJar(),
        redirects: 0, timeout: '30s',
      });
      result.code = r.status;
      if (r.status && (r.body?.byteLength || 0) <= 20971520) {
        result.response = {
          status: String(r.status) + ' ' + (r.status_text || '').replace(/^\d+\s*/, ''),
          headers: Object.entries(r.headers).map(([k,v]) => k + ': ' + v).join('\n'),
          body: r.body ? encoding.b64encode(r.body) : '',
          elapsed_ms: Math.round(r.timings.duration),
        };
      }
    }
    result.passed = check(result.code, {
      'HTTP status': code => expected === null ? code >= 200 && code < 300 : code === expected,
    });
    console.log('INSOMNIUM_STEP ' + JSON.stringify(result));
  }
}
export function handleSummary() { return {}; }
