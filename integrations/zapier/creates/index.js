// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

'use strict';

const { call, filled, id, space, withId } = require('../lib/api');
const { upload } = require('../lib/files');

const LINK = 'blastfurnace://post/p_1';
const files = { key: 'files', label: 'Files', type: 'file', list: true };
const postId = (over) => ({
  key: 'post', label: 'Post ID', type: 'string', placeholder: 'p_…',
  helpText: 'Usually the Post ID from the trigger or an earlier step.', ...over,
});

const createPost = {
  key: 'create_post',
  noun: 'Post',
  display: { label: 'Create Post', description: 'Starts a post in a workspace.' },
  operation: {
    inputFields: [
      space({ required: true }),
      { key: 'title', label: 'Title', type: 'string', required: true },
      { key: 'body', label: 'Text', type: 'text', helpText: 'Markdown works here.' },
      {
        key: 'type', label: 'Type', type: 'string', default: 'discussion',
        choices: {
          discussion: 'Discussion', question: 'Question', decision: 'Decision',
          announcement: 'Announcement', incident: 'Incident', request: 'Request',
          change: 'Change', release: 'Release', idea: 'Idea',
        },
      },
      files,
    ],
    perform: async (z, bundle) => {
      const input = bundle.inputData;
      const body = filled(input, ['title', 'body', 'type']);
      const ids = await upload(z, bundle, input.files);
      if (ids.length) body.files = ids;
      return withId(
        await call(z, bundle, 'POST', `/v1/spaces/${id(input.space)}/posts`, { body }), 'post',
      );
    },
    sample: { id: 'p_1', post: 'p_1', event: 'e_1', link: LINK, via: 'Zapier' },
  },
};

const createReply = {
  key: 'create_reply',
  noun: 'Reply',
  display: { label: 'Create Reply', description: 'Replies to a post.' },
  operation: {
    inputFields: [
      postId({ required: true }),
      {
        key: 'body', label: 'Text', type: 'text', required: true, helpText: 'Markdown works here.',
      },
      {
        key: 'parent', label: 'In Answer To', type: 'string', placeholder: 'c_…',
        helpText: 'The ID of the reply this one answers, if any.',
      },
      files,
    ],
    perform: async (z, bundle) => {
      const input = bundle.inputData;
      const body = filled(input, ['body', 'parent']);
      const ids = await upload(z, bundle, input.files);
      if (ids.length) body.files = ids;
      return withId(
        await call(z, bundle, 'POST', `/v1/posts/${id(input.post)}/comments`, { body }), 'comment',
      );
    },
    sample: { id: 'c_1', comment: 'c_1', post: 'p_1', event: 'e_1', link: LINK, via: 'Zapier' },
  },
};

const createTask = {
  key: 'create_task',
  noun: 'Task',
  display: {
    label: 'Create Task',
    description: 'Adds a task to a post, or to a workspace with a post of its own.',
  },
  operation: {
    inputFields: [
      { key: 'title', label: 'Title', type: 'string', required: true },
      space({ helpText: 'Where to make the task. Not needed when you give a post.' }),
      postId({ helpText: 'Adds the task to this post instead of making a new one.' }),
      {
        key: 'owner', label: 'Owner', type: 'string', placeholder: 'aiko',
        helpText: 'The handle of a member of the workspace.',
      },
      { key: 'due', label: 'Due', type: 'datetime' },
      {
        key: 'priority', label: 'Priority', type: 'string',
        choices: { 0: 'None', 1: 'Low', 2: 'High', 3: 'Urgent' },
      },
      { key: 'labels', label: 'Labels', type: 'string', list: true },
    ],
    perform: async (z, bundle) => {
      const input = bundle.inputData;
      if (!input.post && !input.space) {
        throw new z.errors.Error('Choose a workspace or give a post', 'InvalidData', 400);
      }
      const body = filled(input, ['title', 'labels']);
      if (input.owner) body.owner = String(input.owner).trim().replace(/^@/, '');
      if (input.priority) body.priority = Number(input.priority);
      if (input.due) {
        body.due = Date.parse(input.due);
        if (Number.isNaN(body.due)) {
          throw new z.errors.Error('Due is not a date', 'InvalidData', 400);
        }
      }
      const at = input.post ? `/v1/posts/${id(input.post)}` : `/v1/spaces/${id(input.space)}`;
      return withId(await call(z, bundle, 'POST', `${at}/tasks`, { body }), 'task');
    },
    sample: { id: 't_1', task: 't_1', post: 'p_1', event: 'e_1', link: LINK, via: 'Zapier' },
  },
};

const setTaskStatus = {
  key: 'set_task_status',
  noun: 'Task',
  display: { label: 'Set Task Status', description: 'Moves a task on, or marks it done.' },
  operation: {
    inputFields: [
      { key: 'task', label: 'Task ID', type: 'string', required: true, placeholder: 't_…' },
      {
        key: 'status', label: 'Status', type: 'string', required: true, default: 'done',
        choices: { todo: 'To Do', doing: 'Doing', done: 'Done', cancelled: 'Cancelled' },
      },
    ],
    perform: async (z, bundle) =>
      withId(
        await call(z, bundle, 'POST', `/v1/tasks/${id(bundle.inputData.task)}/status`, {
          body: { status: bundle.inputData.status },
        }),
        'task',
      ),
    sample: { id: 't_1', task: 't_1', post: 'p_1', event: 'e_1', link: LINK, via: 'Zapier' },
  },
};

module.exports = [createPost, createReply, createTask, setTaskStatus];
