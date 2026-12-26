// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

import type {
	IDataObject,
	INodeExecutionData,
	INodeType,
	INodeTypeDescription,
	IPollFunctions,
} from 'n8n-workflow';
import { NodeConnectionTypes } from 'n8n-workflow';
import { anyWorkspaceProperty, api, eventsProperty, getWorkspaces } from '../shared';

/** Pages read in one poll; the rest waits for the next. */
const PAGES = 10;

export class SmithyPollingTrigger implements INodeType {
	description: INodeTypeDescription = {
		displayName: 'Smithy Polling Trigger',
		name: 'smithyPollingTrigger',
		icon: 'file:../../icons/smithy.svg',
		group: ['trigger'],
		version: 1,
		subtitle: '={{$parameter["events"].join(", ")}}',
		description:
			'Asks Smithy for what is new every so often, for an n8n the Smithy server cannot reach',
		defaults: { name: 'Smithy Polling Trigger' },
		polling: true,
		inputs: [],
		outputs: [NodeConnectionTypes.Main],
		credentials: [{ name: 'smithyApi', required: true }],
		codex: { categories: ['Communication', 'Productivity'] },
		properties: [eventsProperty, anyWorkspaceProperty],
	};

	methods = { loadOptions: { getWorkspaces } };

	async poll(this: IPollFunctions): Promise<INodeExecutionData[][] | null> {
		const kept = this.getWorkflowStaticData('node');
		const qs: IDataObject = { events: (this.getNodeParameter('events') as string[]).join(',') };
		const space = this.getNodeParameter('space', '') as string;
		if (space) qs.space = space;

		// Trying it out: show the latest one, and don't move on.
		if (this.getMode() === 'manual') {
			const r = await api(this, 'GET', '/v1/integration/events', { qs: { ...qs, limit: 1 } });
			const events = r.events as IDataObject[];
			return events.length ? [this.helpers.returnJsonArray(events)] : null;
		}
		// Turned on just now: start from here.
		if (typeof kept.next !== 'string') {
			const r = await api(this, 'GET', '/v1/integration/events', { qs: { ...qs, limit: 1 } });
			kept.next = r.next as string;
			return null;
		}
		const found: IDataObject[] = [];
		for (let page = 0; page < PAGES; page++) {
			const r = await api(this, 'GET', '/v1/integration/events', {
				qs: { ...qs, after: kept.next, limit: 100 },
			});
			found.push(...(r.events as IDataObject[]));
			kept.next = r.next as string;
			if (!r.more) break;
		}
		return found.length ? [this.helpers.returnJsonArray(found)] : null;
	}
}
