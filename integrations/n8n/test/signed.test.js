// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

'use strict';

// Needs `npm run build` first.
const assert = require('node:assert');
const { createHmac } = require('node:crypto');
const test = require('node:test');
const { signed } = require('../dist/nodes/SmithyTrigger/SmithyTrigger.node.js');

const secret = 'a secret';
const body = Buffer.from('{"type":"post","title":"窯"}');
const now = () => String(Math.floor(Date.now() / 1000));
const sign = (at, key = secret, raw = body) =>
	'sha256=' + createHmac('sha256', key).update(`${at}.`).update(raw).digest('hex');

test('a delivery the server just signed is taken', () => {
	const at = now();
	assert.ok(signed(secret, at, sign(at), body));
});

test('anything else is refused', () => {
	const at = now();
	const old = String(Number(at) - 3600);
	assert.ok(!signed(secret, at, sign(at, 'another'), body), 'another secret');
	assert.ok(!signed(secret, at, sign(at), Buffer.from('{}')), 'another body');
	assert.ok(!signed(secret, old, sign(old), body), 'an old delivery');
	assert.ok(!signed(secret, at, '', body), 'no signature');
	assert.ok(!signed('', at, sign(at, ''), body), 'no subscription');
	assert.ok(!signed(secret, 'soon', sign('soon'), body), 'no time');
	assert.ok(!signed(secret, at, sign(at)), 'no body');
});
