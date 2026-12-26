// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

import { createHmac, timingSafeEqual } from 'crypto';
import type {
	IDataObject,
	IHookFunctions,
	INodeType,
	INodeTypeDescription,
	IWebhookFunctions,
	IWebhookResponseData,
} from 'n8n-workflow';
import { NodeConnectionTypes } from 'n8n-workflow';
import { anyWorkspaceProperty, api, eventsProperty, getWorkspaces } from '../shared';

/** How far a delivery's time may be from this machine's clock. */
const WINDOW_SECONDS = 300;

export class SmithyTrigger implements INodeType {
	description: INodeTypeDescription = {
		displayName: 'Smithy Trigger',
		name: 'smithyTrigger',
		icon: 'file:../../icons/smithy.svg',
		group: ['trigger'],
		version: 1,
		subtitle: '={{$parameter["events"].join(", ")}}',
		description: 'Starts the workflow at once when something happens in Smithy',
		defaults: { name: 'Smithy Trigger' },
		inputs: [],
		outputs: [NodeConnectionTypes.Main],
		credentials: [{ name: 'smithyApi', required: true }],
		codex: { categories: ['Communication', 'Productivity'] },
		webhooks: [
			{ name: 'default', httpMethod: 'POST', responseMode: 'onReceived', path: 'webhook' },
		],
		properties: [
			{
				displayName:
					'The Smithy server must be able to reach this n8n. If it can\'t, use the Smithy Polling Trigger instead, or ask the server\'s admin to list n8n under "Private hosts webhooks may reach".',
				name: 'notice',
				type: 'notice',
				default: '',
			},
			eventsProperty,
			anyWorkspaceProperty,
		],
	};

	methods = { loadOptions: { getWorkspaces } };

	webhookMethods = {
		default: {
			async checkExists(this: IHookFunctions): Promise<boolean> {
				const kept = this.getWorkflowStaticData('node');
				if (!kept.id || kept.url !== this.getNodeWebhookUrl('default')) return false;
				const { subscriptions } = (await api(this, 'GET', '/v1/integration/subscriptions')) as {
					subscriptions: Array<{ id: string; stopped_at: number | null }>;
				};
				return subscriptions.some((s) => s.id === kept.id && !s.stopped_at);
			},

			async create(this: IHookFunctions): Promise<boolean> {
				const url = this.getNodeWebhookUrl('default');
				const body: IDataObject = { url, events: this.getNodeParameter('events') };
				const space = this.getNodeParameter('space', '') as string;
				if (space) body.space = space;
				const made = await api(this, 'POST', '/v1/integration/subscriptions', { body });
				Object.assign(this.getWorkflowStaticData('node'), {
					id: made.id,
					secret: made.secret,
					url,
				});
				return true;
			},

			async delete(this: IHookFunctions): Promise<boolean> {
				const kept = this.getWorkflowStaticData('node');
				if (kept.id) {
					try {
						await api(this, 'DELETE', `/v1/integration/subscriptions/${String(kept.id)}`);
					} catch (error) {
						// Already gone, or the token was revoked: nothing is left to end.
						if (!['401', '404'].includes(String((error as { httpCode?: string }).httpCode)))
							return false;
					}
				}
				delete kept.id;
				delete kept.secret;
				delete kept.url;
				return true;
			},
		},
	};

	async webhook(this: IWebhookFunctions): Promise<IWebhookResponseData> {
		const kept = this.getWorkflowStaticData('node');
		const headers = this.getHeaderData() as Record<string, string | undefined>;
		const raw = this.getRequestObject().rawBody;
		if (
			!signed(
				String(kept.secret ?? ''),
				headers['x-blastfurnace-timestamp'] ?? '',
				headers['x-blastfurnace-signature'] ?? '',
				raw,
			)
		) {
			this.getResponseObject().status(401).json({ error: 'bad signature' });
			return { noWebhookResponse: true };
		}
		return { workflowData: [this.helpers.returnJsonArray(this.getBodyData())] };
	}
}

/** Whether the server signed `raw`, just now, with the subscription's secret. */
export function signed(secret: string, at: string, signature: string, raw?: Buffer): boolean {
	if (!secret || !raw || !/^\d+$/.test(at)) return false;
	if (Math.abs(Date.now() / 1000 - Number(at)) > WINDOW_SECONDS) return false;
	const want = createHmac('sha256', secret).update(`${at}.`).update(raw).digest();
	const got = Buffer.from(signature.replace(/^sha256=/, ''), 'hex');
	return got.length === want.length && timingSafeEqual(got, want);
}
