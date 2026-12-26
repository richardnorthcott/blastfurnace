// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

'use strict';

// Against a real server: SMITHY_URL and SMITHY_TOKEN (every scope but sms,
// one workspace). Without them only the offline checks run.
process.env.SMITHY_TEST_HTTP = '1';
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const zapier = require('zapier-platform-core');
const App = require('../index');
const { nameOf } = require('../lib/files');

const run = zapier.createAppTester(App);
const authData = { url: `${process.env.SMITHY_URL}/`, token: process.env.SMITHY_TOKEN };
const live = { skip: !process.env.SMITHY_URL };

test('a file keeps its name', () => {
  assert.equal(nameOf(`attachment; filename*=UTF-8''%E8%AB%8B.pdf`, 'https://x/y'), '請.pdf');
  assert.equal(nameOf('attachment; filename="a b.pdf"', 'https://x/y'), 'a b.pdf');
  assert.equal(nameOf(null, 'https://x/dir/c.png?s=1'), 'c.png');
});

test('signs in, lists workspaces, writes, and hears of it', live, async () => {
  const me = await run(App.authentication.test, { authData });
  assert.equal(me.kind, 'integration');
  const [ws] = await run(App.triggers.workspace.operation.perform, { authData });
  const act = (key, inputData) =>
    run(App.creates[key].operation.perform, { authData, inputData });

  // A file of its own server, over one piece long; the token stays home.
  let asked;
  const big = Buffer.alloc(2_000_000, 'x');
  const host = http
    .createServer((q, r) => {
      asked = q.headers;
      r.setHeader('content-type', 'text/plain');
      r.end(big);
    })
    .listen(0, '127.0.0.1');
  await new Promise((r) => host.once('listening', r));
  const made = await act('create_post', {
    space: ws.id, title: 'From Zapier', body: 'Hi', type: 'question',
    files: [`http://127.0.0.1:${host.address().port}/big.txt`],
  });
  host.close();
  assert.equal(made.files[0].file.size, big.length);
  assert.equal(asked.authorization, undefined);
  assert.match((await act('create_reply', { post: made.post, body: 'And more' })).id, /^c_/);
  const t = await act('create_task', {
    post: made.post, title: 'Look', due: '2027-01-05T00:00:00Z', priority: '2', labels: ['z'],
  });
  assert.match((await act('create_task', { space: ws.id, title: 'Alone' })).id, /^t_/);
  assert.equal((await act('set_task_status', { task: t.id, status: 'done' })).task, t.id);
  await assert.rejects(act('create_task', { title: 'Nowhere' }), /workspace or give a post/);
  await assert.rejects(act('create_post', { space: 's_none', title: 'x' }), /isn't for that space/);

  // Turned on, heard, and turned off.
  const trigger = App.triggers.new_post.operation;
  const zap = { authData, inputData: { space: ws.id } };
  const got = await run(trigger.performList, zap);
  assert.ok(got.length > 0 && got[0].post.title, JSON.stringify(got));
  const subscribeData = await run(trigger.performSubscribe, {
    ...zap, targetUrl: 'http://127.0.0.1:9/hooks/standard/1/abc',
  });
  assert.match(subscribeData.id, /^is_/);
  await run(trigger.performUnsubscribe, { ...zap, subscribeData });
  await run(trigger.performUnsubscribe, { ...zap, subscribeData });
  await assert.rejects(
    run(App.authentication.test, { authData: { ...authData, token: 'bfit_no' } }), /revoked|unauthorized/,
  );
});
