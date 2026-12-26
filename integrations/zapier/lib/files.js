// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

'use strict';

const { createHash } = require('node:crypto');
const { call } = require('./api');

/** Uploads go in pieces under every server's request limit. */
const PIECE = 900 * 1024;

/** Fetches the files a step was given and sends them up; answers their ids. */
const upload = async (z, bundle, urls) => {
  const ids = [];
  for (const url of [].concat(urls || []).filter(Boolean)) {
    const got = await z.request({ url, raw: true });
    const bytes = await got.buffer();
    const send = (path, from) =>
      call(z, bundle, 'POST', path, {
        body: bytes.subarray(from, from + PIECE),
        headers: { 'Content-Type': 'application/octet-stream' },
      });
    const { upload: up } = await send('/v1/files/uploads', 0);
    for (let from = PIECE; from < bytes.length; from += PIECE) {
      await send(`/v1/files/uploads/${up}?offset=${from}`, from);
    }
    const done = await call(z, bundle, 'POST', `/v1/files/uploads/${up}/finish`, {
      body: {
        name: nameOf(got.headers.get('content-disposition'), url),
        mime: got.headers.get('content-type') || undefined,
        sha256: createHash('sha256').update(bytes).digest('hex'),
      },
    });
    ids.push(done.file.id);
  }
  return ids;
};

const nameOf = (disposition, url) => {
  const text = disposition || '';
  const wide = /filename\*=UTF-8''([^;]+)/i.exec(text);
  const plain = /filename="?([^";]+)"?/i.exec(text);
  try {
    if (wide) return decodeURIComponent(wide[1]);
    if (plain) return plain[1];
    return decodeURIComponent(new URL(url).pathname.split('/').pop()) || 'file';
  } catch {
    return 'file';
  }
};

module.exports = { upload, nameOf };
