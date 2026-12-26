// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

import type {
	IDataObject,
	IExecuteFunctions,
	IHookFunctions,
	IHttpRequestMethods,
	IHttpRequestOptions,
	ILoadOptionsFunctions,
	INodePropertyOptions,
	INodeProperties,
	IPollFunctions,
	JsonObject,
} from 'n8n-workflow';
import { NodeApiError } from 'n8n-workflow';

type Context = IExecuteFunctions | IHookFunctions | ILoadOptionsFunctions | IPollFunctions;

/** The server's address as typed, without a slash at the end. */
export async function baseUrl(ctx: Context): Promise<string> {
	const { url } = await ctx.getCredentials<{ url: string }>('smithyApi');
	return url.trim().replace(/\/+$/, '');
}

/** One request to the server, signed in with the token. */
export async function api(
	ctx: Context,
	method: IHttpRequestMethods,
	path: string,
	options: Partial<IHttpRequestOptions> = {},
): Promise<IDataObject> {
	const request: IHttpRequestOptions = {
		method,
		url: `${await baseUrl(ctx)}${path}`,
		json: true,
		...options,
	};
	try {
		return await ctx.helpers.httpRequestWithAuthentication.call(ctx, 'smithyApi', request);
	} catch (error) {
		const said = describe(error as Refusal);
		// n8n has often wrapped the answer already; wrapping it again changes nothing.
		if (said && error instanceof NodeApiError) error.message = said;
		throw new NodeApiError(ctx.getNode(), error as JsonObject, said ? { message: said } : {});
	}
}

interface Refusal {
	response?: { data?: { error?: string }; body?: { error?: string } };
	context?: { data?: { error?: string } };
}

/** The server says what is wrong in `error`; show that, not just the status. */
function describe(error: Refusal): string | undefined {
	const said =
		error.response?.data?.error ?? error.response?.body?.error ?? error.context?.data?.error;
	return typeof said === 'string' ? said : undefined;
}

/** The workspaces the token reaches, for a menu. */
export async function getWorkspaces(this: ILoadOptionsFunctions): Promise<INodePropertyOptions[]> {
	const me = await api(this, 'GET', '/v1/integration');
	const spaces = (me.spaces ?? []) as Array<{ id: string; name: string | null; member: boolean }>;
	return spaces
		.filter((s) => s.member)
		.map((s) => ({ name: s.name ?? s.id, value: s.id }))
		.sort((a, b) => a.name.localeCompare(b.name));
}

export const eventsProperty: INodeProperties = {
	displayName: 'Events',
	name: 'events',
	type: 'multiOptions',
	required: true,
	default: ['post'],
	description: 'What starts the workflow',
	options: [
		{ name: 'Form Answered', value: 'form_submitted' },
		{ name: 'List Item Added or Changed', value: 'list_item' },
		{ name: 'New Post', value: 'post' },
		{ name: 'New Reply', value: 'comment' },
		{ name: 'New Task', value: 'task' },
		{ name: 'Post Resolved', value: 'post_resolved' },
		{ name: 'Reaction Added', value: 'reaction' },
		{ name: 'Task Done', value: 'task_done' },
	],
};

export const anyWorkspaceProperty: INodeProperties = {
	displayName: 'Workspace Name or ID',
	name: 'space',
	type: 'options',
	typeOptions: { loadOptionsMethod: 'getWorkspaces' },
	default: '',
	description:
		'Only this workspace; leave empty for every workspace the token reaches. Choose from the list, or specify an ID using an <a href="https://docs.n8n.io/code/expressions/">expression</a>.',
};
