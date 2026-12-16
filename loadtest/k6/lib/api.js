// The phase-1 routes the scenarios call, and the metrics they record. Every response adds to
// `http_5xx` (0 or 1), so the metric exists even when nothing fails, except a write refused
// while a tenant move fences the organization (503 `tenant_moving`, phase 8): that one counts in
// `http_fenced` and is retried after its Retry-After, so it is neither a 5xx nor a lost upload.

import http from 'k6/http';
import { check, sleep } from 'k6';
import { Counter, Trend } from 'k6/metrics';

import { settings } from './config.js';
import { LONG_REQUEST } from './executor.js';
import { tenant } from './tenants.js';

// One folder page, in milliseconds (the "p99 folder listing" target is per page).
export const listingDuration = new Trend('listing_duration', true);
// One simple upload from the request to its 201, its commit included, in milliseconds.
export const uploadDuration = new Trend('upload_duration', true);
// Plaintext bytes of downloads that arrived whole. Every download started is finished (the
// executors' gracefulStop, executor.js), so whole files account for every byte sent.
export const downloadBytes = new Counter('download_bytes');
export const http5xx = new Counter('http_5xx');
export const uploads = new Counter('uploads');
export const httpFenced = new Counter('http_fenced');

// How long a fenced write is retried: past `move.max_fenced_seconds` (300 s by default) a move
// aborts and unfences the tenant.
const FENCE_WAIT_MS = 330 * 1000;

function auth(extra) {
  return Object.assign({ Authorization: `Bearer ${tenant().token}` }, extra);
}

// A 503 `tenant_moving`: the write did nothing and may be sent again (docs/api/conventions.md).
export function fenced(res) {
  if (res.status !== 503) {
    return false;
  }
  try {
    return res.json('code') === 'tenant_moving';
  } catch (_) {
    return false;
  }
}

function record(res) {
  if (fenced(res)) {
    httpFenced.add(1);
    return;
  }
  http5xx.add(res.status >= 500 ? 1 : 0);
}

// The answer's Retry-After in seconds; 5 when it is absent or an HTTP-date.
export function retryAfterSeconds(res) {
  const seconds = Number(res.headers['Retry-After']);
  return Number.isFinite(seconds) && seconds >= 0 ? seconds : 5;
}

// Sends `request()` again after each fenced answer's Retry-After, for at most FENCE_WAIT_MS.
function untilUnfenced(request) {
  const deadline = Date.now() + FENCE_WAIT_MS;
  let res = request();
  record(res);
  while (fenced(res) && Date.now() < deadline) {
    sleep(retryAfterSeconds(res));
    res = request();
    record(res);
  }
  return res;
}

function pageUrl(folderId, pageSize, pageToken) {
  const base = `${settings.url}/v1/files?parentId=${folderId}&pageSize=${pageSize}`;
  return pageToken ? `${base}&pageToken=${encodeURIComponent(pageToken)}` : base;
}

// Lists every child of a folder page by page; returns how many children it saw.
export function listFolder(folderId, pageSize) {
  let pageToken;
  let seen = 0;
  do {
    const res = http.get(pageUrl(folderId, pageSize, pageToken), {
      headers: auth(),
      tags: { name: 'listing' },
    });
    record(res);
    if (!check(res, { 'listing answers 200': (r) => r.status === 200 })) {
      return seen;
    }
    listingDuration.add(res.timings.duration);
    seen += res.json('files.#');
    pageToken = res.json('nextPageToken');
  } while (pageToken);
  return seen;
}

// Downloads a file's current version, discarding the body as it arrives.
export function download(file) {
  const res = http.get(`${settings.url}/v1/files/${file.id}/content`, {
    headers: auth(),
    responseType: 'none',
    timeout: LONG_REQUEST,
    tags: { name: 'download' },
  });
  record(res);
  const whole = check(res, {
    'download answers 200': (r) => r.status === 200,
    'download arrives whole': (r) => !r.error && Number(r.headers['Content-Length'] ?? file.size) === file.size,
  });
  if (whole) {
    downloadBytes.add(file.size);
  }
  return whole;
}

// A simple upload (one request) of `body` as a new file in `folderId`.
export function upload(folderId, name, body) {
  const query = `uploadType=media&parentId=${folderId}&name=${encodeURIComponent(name)}`;
  const res = untilUnfenced(() => http.post(`${settings.url}/v1/files?${query}`, body, {
    headers: auth({ 'Content-Type': 'application/octet-stream' }),
    timeout: LONG_REQUEST,
    tags: { name: 'upload' },
  }));
  const created = check(res, { 'upload answers 201': (r) => r.status === 201 });
  if (created) {
    uploads.add(1);
    uploadDuration.add(res.timings.duration);
  }
  return created;
}
