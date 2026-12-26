// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

'use strict';

/** The server's address as typed, without a slash at the end. */
const base = (bundle) => String(bundle.authData.url || '').trim().replace(/\/+$/, '');

/** Signs in requests to the server, and only those: not a file's address. */
const signIn = (request, z, bundle) => {
  const at = base(bundle);
  if (at && (request.url === at || request.url.startsWith(`${at}/`))) {
    if (!/^https:\/\//i.test(at) && !process.env.SMITHY_TEST_HTTP) {
      throw new z.errors.Error('The server address must start with https://', 'InvalidData', 400);
    }
    request.headers = { ...request.headers, Authorization: `Bearer ${bundle.authData.token}` };
  }
  return request;
};

/** Shows what the server said was wrong, in its own words. */
const explain = (response, z) => {
  if (response.status < 400) return response;
  let said;
  try {
    said = JSON.parse(response.content).error;
  } catch {
    said = undefined;
  }
  const words = said || `The server answered ${response.status}`;
  if (response.status === 401) throw new z.errors.RefreshAuthError(words);
  if (response.status === 429) {
    throw new z.errors.ThrottledError(words, Number(response.getHeader('retry-after')) || 60);
  }
  throw new z.errors.Error(words, 'SmithyError', response.status);
};

const call = async (z, bundle, method, path, options = {}) =>
  (await z.request({ method, url: `${base(bundle)}${path}`, ...options })).data;

/** Only what was filled in. */
const filled = (from, keys) =>
  Object.fromEntries(
    keys.filter((k) => from[k] !== undefined && from[k] !== '').map((k) => [k, from[k]]),
  );

const id = (value) => encodeURIComponent(String(value).trim());

const space = (over = {}) => ({
  key: 'space',
  label: 'Workspace',
  type: 'string',
  dynamic: 'workspace.id.name',
  ...over,
});

/** Zapier reads a write's `id` to tell one from another. */
const withId = (answer, key) => ({ id: answer[key], ...answer });

module.exports = { base, call, explain, filled, id, signIn, space, withId };
