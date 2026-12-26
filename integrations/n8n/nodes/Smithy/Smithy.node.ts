// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

import { createHash } from 'crypto';
import type {
	IDataObject,
	IExecuteFunctions,
	INodeExecutionData,
	INodeType,
	INodeTypeDescription,
	JsonObject,
} from 'n8n-workflow';
import { NodeApiError, NodeConnectionTypes, NodeOperationError } from 'n8n-workflow';
import { anyWorkspaceProperty, api, eventsProperty, getWorkspaces } from '../shared';

/** Uploads go in pieces under every server's request limit. */
const PIECE = 900 * 1024;

export class Smithy implements INodeType {
	description: INodeTypeDescription = {
		displayName: 'Smithy',
		name: 'smithy',
		icon: 'file:../../icons/smithy.svg',
		group: ['output'],
		version: 1,
		subtitle: '={{$parameter["operation"] + ": " + $parameter["resource"]}}',
		description: 'Post, reply and make tasks in Smithy',
		defaults: { name: 'Smithy' },
		usableAsTool: true,
		inputs: [NodeConnectionTypes.Main],
		outputs: [NodeConnectionTypes.Main],
		credentials: [{ name: 'smithyApi', required: true }],
		codex: { categories: ['Communication', 'Productivity'] },
		properties: [
			{
				displayName: 'Resource',
				name: 'resource',
				type: 'options',
				noDataExpression: true,
				options: [
					{ name: 'Event', value: 'event' },
					{ name: 'Post', value: 'post' },
					{ name: 'Reply', value: 'reply' },
					{ name: 'Task', value: 'task' },
				],
				default: 'post',
			},
			{
				displayName: 'Operation',
				name: 'operation',
				type: 'options',
				noDataExpression: true,
				displayOptions: { show: { resource: ['event'] } },
				options: [
					{
						name: 'Get Many',
						value: 'getAll',
						description: 'Get the most recent things that happened',
						action: 'Get many events',
					},
				],
				default: 'getAll',
			},
			{
				displayName: 'Operation',
				name: 'operation',
				type: 'options',
				noDataExpression: true,
				displayOptions: { show: { resource: ['post'] } },
				options: [
					{
						name: 'Create',
						value: 'create',
						description: 'Start a post in a workspace',
						action: 'Create a post',
					},
					{
						name: 'Get',
						value: 'get',
						description: 'Get a post with its replies',
						action: 'Get a post',
					},
				],
				default: 'create',
			},
			{
				displayName: 'Operation',
				name: 'operation',
				type: 'options',
				noDataExpression: true,
				displayOptions: { show: { resource: ['reply'] } },
				options: [
					{
						name: 'Create',
						value: 'create',
						description: 'Reply to a post',
						action: 'Create a reply',
					},
				],
				default: 'create',
			},
			{
				displayName: 'Operation',
				name: 'operation',
				type: 'options',
				noDataExpression: true,
				displayOptions: { show: { resource: ['task'] } },
				options: [
					{
						name: 'Create',
						value: 'create',
						description: 'Add a task to a post, or to a workspace with a post of its own',
						action: 'Create a task',
					},
					{
						name: 'Set Status',
						value: 'setStatus',
						description: 'Move a task on, or mark it done',
						action: 'Set the status of a task',
					},
				],
				default: 'create',
			},

			// Where
			{
				displayName: 'Add To',
				name: 'addTo',
				type: 'options',
				required: true,
				displayOptions: { show: { resource: ['task'], operation: ['create'] } },
				options: [
					{ name: 'A Post', value: 'post' },
					{ name: 'A Workspace', value: 'space' },
				],
				default: 'space',
				description: 'In a workspace, the task gets a post of its own',
			},
			{
				displayName: 'Workspace Name or ID',
				name: 'space',
				type: 'options',
				typeOptions: { loadOptionsMethod: 'getWorkspaces' },
				required: true,
				default: '',
				displayOptions: { show: { resource: ['post'], operation: ['create'] } },
				description:
					'Choose from the list, or specify an ID using an <a href="https://docs.n8n.io/code/expressions/">expression</a>',
			},
			{
				displayName: 'Workspace Name or ID',
				name: 'space',
				type: 'options',
				typeOptions: { loadOptionsMethod: 'getWorkspaces' },
				required: true,
				default: '',
				displayOptions: { show: { resource: ['task'], operation: ['create'], addTo: ['space'] } },
				description:
					'Choose from the list, or specify an ID using an <a href="https://docs.n8n.io/code/expressions/">expression</a>',
			},
			{
				displayName: 'Post ID',
				name: 'post',
				type: 'string',
				required: true,
				default: '',
				placeholder: 'p_…',
				displayOptions: { show: { resource: ['reply'] } },
				description: 'The post to reply to, such as the one that started the workflow',
			},
			{
				displayName: 'Post ID',
				name: 'post',
				type: 'string',
				required: true,
				default: '',
				placeholder: 'p_…',
				displayOptions: { show: { resource: ['post'], operation: ['get'] } },
			},
			{
				displayName: 'Post ID',
				name: 'post',
				type: 'string',
				required: true,
				default: '',
				placeholder: 'p_…',
				displayOptions: { show: { resource: ['task'], operation: ['create'], addTo: ['post'] } },
			},
			{
				displayName: 'Task ID',
				name: 'task',
				type: 'string',
				required: true,
				default: '',
				placeholder: 't_…',
				displayOptions: { show: { resource: ['task'], operation: ['setStatus'] } },
			},

			// What
			{
				displayName: 'Title',
				name: 'title',
				type: 'string',
				required: true,
				default: '',
				displayOptions: { show: { resource: ['post', 'task'], operation: ['create'] } },
			},
			{
				displayName: 'Text',
				name: 'body',
				type: 'string',
				typeOptions: { rows: 4 },
				default: '',
				displayOptions: { show: { resource: ['post'], operation: ['create'] } },
				description: 'The post itself, in Markdown',
			},
			{
				displayName: 'Text',
				name: 'body',
				type: 'string',
				typeOptions: { rows: 4 },
				required: true,
				default: '',
				displayOptions: { show: { resource: ['reply'] } },
				description: 'The reply, in Markdown',
			},
			{
				displayName: 'Status',
				name: 'status',
				type: 'options',
				required: true,
				options: [
					{ name: 'Cancelled', value: 'cancelled' },
					{ name: 'Doing', value: 'doing' },
					{ name: 'Done', value: 'done' },
					{ name: 'To Do', value: 'todo' },
				],
				default: 'done',
				displayOptions: { show: { resource: ['task'], operation: ['setStatus'] } },
				description: "One of these, or a workspace's own status by ID using an expression",
			},
			{
				displayName: 'Additional Fields',
				name: 'fields',
				type: 'collection',
				placeholder: 'Add Field',
				default: {},
				displayOptions: { show: { resource: ['post'], operation: ['create'] } },
				options: [
					{
						displayName: 'Files From',
						name: 'binary',
						type: 'string',
						default: 'data',
						hint: 'The names of input binary fields with files to attach, separated by commas',
					},
					{
						displayName: 'Idempotency Key',
						name: 'key',
						type: 'string',
						default: '',
						description:
							'Something unique to this post, such as an order number. Sent again within a day, the same key makes no second post.',
					},
					{
						displayName: 'Type',
						name: 'type',
						type: 'options',
						options: [
							{ name: 'Announcement', value: 'announcement' },
							{ name: 'Change', value: 'change' },
							{ name: 'Decision', value: 'decision' },
							{ name: 'Discussion', value: 'discussion' },
							{ name: 'Idea', value: 'idea' },
							{ name: 'Incident', value: 'incident' },
							{ name: 'Question', value: 'question' },
							{ name: 'Release', value: 'release' },
							{ name: 'Request', value: 'request' },
						],
						default: 'discussion',
					},
				],
			},
			{
				displayName: 'Additional Fields',
				name: 'fields',
				type: 'collection',
				placeholder: 'Add Field',
				default: {},
				displayOptions: { show: { resource: ['reply'] } },
				options: [
					{
						displayName: 'Files From',
						name: 'binary',
						type: 'string',
						default: 'data',
						hint: 'The names of input binary fields with files to attach, separated by commas',
					},
					{
						displayName: 'Idempotency Key',
						name: 'key',
						type: 'string',
						default: '',
						description:
							'Something unique to this reply. Sent again within a day, the same key makes no second reply.',
					},
					{
						displayName: 'In Answer To',
						name: 'parent',
						type: 'string',
						default: '',
						placeholder: 'c_…',
						description: 'The ID of the reply this one answers',
					},
				],
			},
			{
				displayName: 'Additional Fields',
				name: 'fields',
				type: 'collection',
				placeholder: 'Add Field',
				default: {},
				displayOptions: { show: { resource: ['task'], operation: ['create'] } },
				options: [
					{ displayName: 'Due', name: 'due', type: 'dateTime', default: '' },
					{
						displayName: 'Labels',
						name: 'labels',
						type: 'string',
						default: '',
						description: 'Separated by commas',
					},
					{
						displayName: 'Owner',
						name: 'owner',
						type: 'string',
						default: '',
						placeholder: 'aiko',
						description: 'The handle of a member of the workspace',
					},
					{
						displayName: 'Priority',
						name: 'priority',
						type: 'options',
						options: [
							{ name: 'None', value: 0 },
							{ name: 'Low', value: 1 },
							{ name: 'High', value: 2 },
							{ name: 'Urgent', value: 3 },
						],
						default: 0,
					},
				],
			},

			// Events
			{ ...eventsProperty, displayOptions: { show: { resource: ['event'] } } },
			{ ...anyWorkspaceProperty, displayOptions: { show: { resource: ['event'] } } },
			{
				displayName: 'Limit',
				name: 'limit',
				type: 'number',
				typeOptions: { minValue: 1, maxValue: 100 },
				default: 50,
				displayOptions: { show: { resource: ['event'] } },
				description: 'Max number of results to return',
			},
		],
	};

	methods = { loadOptions: { getWorkspaces } };

	async execute(this: IExecuteFunctions): Promise<INodeExecutionData[][]> {
		const out: INodeExecutionData[] = [];
		const items = this.getInputData();
		for (let i = 0; i < items.length; i++) {
			try {
				for (const json of await one(this, i)) out.push({ json, pairedItem: { item: i } });
			} catch (error) {
				if (this.continueOnFail()) {
					out.push({ json: { error: (error as Error).message }, pairedItem: { item: i } });
					continue;
				}
				if (error instanceof NodeOperationError)
					throw new NodeOperationError(this.getNode(), error, { itemIndex: i });
				throw new NodeApiError(this.getNode(), error as JsonObject, {
					message: (error as Error).message,
					itemIndex: i,
				});
			}
		}
		return [out];
	}
}

const words = (list: string): string[] =>
	list
		.split(',')
		.map((w) => w.trim())
		.filter((w) => w !== '');

async function one(ctx: IExecuteFunctions, i: number): Promise<IDataObject[]> {
	const text = (name: string) => String(ctx.getNodeParameter(name, i, '')).trim();
	const id = (name: string) => {
		const v = text(name);
		if (!v) throw new NodeOperationError(ctx.getNode(), `${name} is empty`, { itemIndex: i });
		return encodeURIComponent(v);
	};
	const what = `${text('resource')}.${text('operation')}`;
	const fields = ctx.getNodeParameter('fields', i, {}) as IDataObject;
	const headers: IDataObject = fields.key ? { 'Idempotency-Key': String(fields.key) } : {};

	switch (what) {
		case 'post.create': {
			const body: IDataObject = { title: text('title'), body: ctx.getNodeParameter('body', i) };
			if (fields.type) body.type = fields.type;
			if (fields.binary) body.files = await upload(ctx, i, String(fields.binary));
			return [await api(ctx, 'POST', `/v1/spaces/${id('space')}/posts`, { body, headers })];
		}
		case 'post.get':
			return [await api(ctx, 'GET', `/v1/posts/${id('post')}`)];
		case 'reply.create': {
			const body: IDataObject = { body: ctx.getNodeParameter('body', i) };
			if (fields.parent) body.parent = fields.parent;
			if (fields.binary) body.files = await upload(ctx, i, String(fields.binary));
			return [await api(ctx, 'POST', `/v1/posts/${id('post')}/comments`, { body, headers })];
		}
		case 'task.create': {
			const body: IDataObject = { title: text('title') };
			if (fields.owner) body.owner = String(fields.owner).trim().replace(/^@/, '');
			if (fields.due) {
				const due = new Date(String(fields.due)).getTime();
				if (Number.isNaN(due))
					throw new NodeOperationError(ctx.getNode(), 'Due is not a date', { itemIndex: i });
				body.due = due;
			}
			if (fields.priority) body.priority = fields.priority;
			if (fields.labels) body.labels = words(String(fields.labels));
			const at = text('addTo') === 'post' ? `/v1/posts/${id('post')}` : `/v1/spaces/${id('space')}`;
			return [await api(ctx, 'POST', `${at}/tasks`, { body })];
		}
		case 'task.setStatus':
			return [
				await api(ctx, 'POST', `/v1/tasks/${id('task')}/status`, {
					body: { status: text('status') },
				}),
			];
		case 'event.getAll': {
			const qs: IDataObject = {
				events: (ctx.getNodeParameter('events', i) as string[]).join(','),
				limit: ctx.getNodeParameter('limit', i),
			};
			if (text('space')) qs.space = text('space');
			const r = await api(ctx, 'GET', '/v1/integration/events', { qs });
			return r.events as IDataObject[];
		}
		default:
			throw new NodeOperationError(ctx.getNode(), `Unknown operation ${what}`, { itemIndex: i });
	}
}

/** Sends an item's files up, in pieces; answers their ids for the post. */
async function upload(ctx: IExecuteFunctions, i: number, names: string): Promise<string[]> {
	const ids: string[] = [];
	for (const name of words(names)) {
		const meta = ctx.helpers.assertBinaryData(i, name);
		const bytes = await ctx.helpers.getBinaryDataBuffer(i, name);
		const headers = { 'Content-Type': 'application/octet-stream' };
		const send = async (path: string, from: number) =>
			await api(ctx, 'POST', path, {
				body: bytes.subarray(from, from + PIECE),
				headers,
				json: false,
			}).then((r) => (typeof r === 'string' ? (JSON.parse(r) as IDataObject) : r));
		const first = await send('/v1/files/uploads', 0);
		const at = `/v1/files/uploads/${String(first.upload)}`;
		for (let from = PIECE; from < bytes.length; from += PIECE)
			await send(`${at}?offset=${from}`, from);
		const done = await api(ctx, 'POST', `${at}/finish`, {
			body: {
				name: meta.fileName ?? name,
				mime: meta.mimeType,
				sha256: createHash('sha256').update(bytes).digest('hex'),
			},
		});
		ids.push(String((done.file as IDataObject).id));
	}
	return ids;
}
