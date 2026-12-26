// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

'use strict';

const { call, id, space } = require('../lib/api');

const who = { id: 'a_1', handle: 'aiko', name: 'Aiko Tanaka', agent: false };
const post = {
  id: 'p_1', title: 'Kiln is hot', body: '1200 degrees', type: 'discussion', state: 'open',
  link: 'blastfurnace://post/p_1', author: who,
};
const sample = (type, more) => ({
  id: 'e_1', type, at: 1797800000000, space: { id: 's_1', name: 'Studio' }, author: who, post, ...more,
});
const task = {
  id: 't_1', title: 'Open the kiln', status: 'todo', owner: who, due: 1797900000000, priority: 2,
  labels: ['kiln'],
};

/** A trigger the server tells at once, by subscribing the Zap's address. */
const trigger = (key, type, noun, label, description, more = {}) => ({
  key,
  noun,
  display: { label, description },
  operation: {
    type: 'hook',
    inputFields: [space({ helpText: 'Leave empty for every workspace the token reaches.' })],
    performSubscribe: (z, bundle) =>
      call(z, bundle, 'POST', '/v1/integration/subscriptions', {
        body: { url: bundle.targetUrl, events: [type], space: bundle.inputData.space || undefined },
      }),
    performUnsubscribe: async (z, bundle) => {
      try {
        return await call(
          z, bundle, 'DELETE', `/v1/integration/subscriptions/${id(bundle.subscribeData.id)}`,
        );
      } catch (e) {
        // Gone already: the server ended it, or the token was revoked.
        if (/not found|unauthorized/.test(e.message)) return {};
        throw e;
      }
    },
    perform: (z, bundle) => [bundle.cleanedRequest],
    performList: async (z, bundle) => {
      const params = { events: type, limit: 3 };
      if (bundle.inputData.space) params.space = bundle.inputData.space;
      const { events } = await call(z, bundle, 'GET', '/v1/integration/events', { params });
      return events.reverse();
    },
    sample: sample(type, more),
  },
});

module.exports = [
  trigger('new_post', 'post', 'Post', 'New Post', 'Triggers when someone starts a post.'),
  trigger('new_reply', 'comment', 'Reply', 'New Reply', 'Triggers when someone replies to a post.', {
    comment: { id: 'c_1', body: 'On my way', parent: null },
  }),
  trigger('new_task', 'task', 'Task', 'New Task', 'Triggers when a task is made.', { task }),
  trigger('task_done', 'task_done', 'Task', 'Task Done', 'Triggers when a task is marked done.', {
    task: { ...task, status: 'done' },
  }),
  trigger(
    'post_resolved', 'post_resolved', 'Post', 'Post Resolved', 'Triggers when a post is resolved.',
    { post: { ...post, state: 'resolved' } },
  ),
  trigger(
    'new_reaction', 'reaction', 'Reaction', 'New Reaction',
    'Triggers when someone reacts to a post or reply.', { emoji: '🔥' },
  ),
  trigger(
    'form_answered', 'form_submitted', 'Form Response', 'Form Answered',
    'Triggers when someone answers an intake form.',
    {
      form: { id: 'f_1', title: 'Feedback', slug: 'feedback' },
      submission: { id: 'fs_1', answers: { name: 'Mika' }, via: 'public' },
    },
  ),
  trigger(
    'list_item', 'list_item', 'List Item', 'List Item Added or Changed',
    'Triggers when an item in a list is added or changed.',
    { post: undefined, list: { id: 'l_1', name: 'Glazes' }, item: { id: 'i_1', values: {} } },
  ),
  {
    key: 'workspace',
    noun: 'Workspace',
    display: {
      label: 'List of Workspaces',
      description: 'The workspaces the token reaches, for menus.',
      hidden: true,
    },
    operation: {
      perform: async (z, bundle) =>
        (await call(z, bundle, 'GET', '/v1/integration')).spaces
          .filter((s) => s.member)
          .map(({ id, name }) => ({ id, name: name || id })),
      sample: { id: 's_1', name: 'Studio' },
    },
  },
];
