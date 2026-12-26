// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

import type {
	IAuthenticateGeneric,
	ICredentialTestRequest,
	ICredentialType,
	Icon,
	INodeProperties,
} from 'n8n-workflow';

export class SmithyApi implements ICredentialType {
	name = 'smithyApi';

	displayName = 'Smithy API';

	icon: Icon = 'file:../icons/smithy.svg';

	documentationUrl =
		'https://github.com/richardnorthcott/blastfurnace/tree/main/integrations/n8n#credentials';

	properties: INodeProperties[] = [
		{
			displayName: 'Server Address',
			name: 'url',
			type: 'string',
			default: '',
			required: true,
			placeholder: 'https://smithy.example.com',
			description: 'The address of your Smithy (Blastfurnace) server',
		},
		{
			displayName: 'Integration Token',
			name: 'token',
			type: 'string',
			typeOptions: { password: true },
			default: '',
			required: true,
			placeholder: 'bfit_…',
			description:
				'Made in Smithy, under Settings > Integrations > New Token. Pick the workspaces n8n may reach and what it may do there.',
		},
	];

	authenticate: IAuthenticateGeneric = {
		type: 'generic',
		properties: { headers: { Authorization: '=Bearer {{$credentials.token}}' } },
	};

	test: ICredentialTestRequest = {
		request: {
			baseURL: '={{$credentials.url.trim().replace(/\\/+$/, "")}}',
			url: '/v1/integration',
		},
	};
}
