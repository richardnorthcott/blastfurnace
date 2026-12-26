// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: MIT

'use strict';

const { call, explain, signIn } = require('./lib/api');
const triggers = require('./triggers');
const creates = require('./creates');

const byKey = (list) => Object.fromEntries(list.map((x) => [x.key, x]));

module.exports = {
  version: require('./package.json').version,
  platformVersion: require('zapier-platform-core').version,
  authentication: {
    type: 'custom',
    fields: [
      {
        key: 'url', label: 'Server Address', type: 'string', required: true,
        placeholder: 'https://smithy.example.com',
        helpText: 'The https address of your Smithy (Blastfurnace) server. Zapier must be able to reach it.',
      },
      {
        key: 'token', label: 'Integration Token', type: 'password', required: true,
        helpText:
          'In Smithy, open Settings, then Integrations, then New Token. Pick the workspaces Zapier may reach, and turn on everything it should do. "See new activity" is needed for triggers.',
      },
    ],
    test: (z, bundle) => call(z, bundle, 'GET', '/v1/integration'),
    connectionLabel: '{{name}} ({{integration}})',
  },
  beforeRequest: [signIn],
  afterResponse: [explain],
  triggers: byKey(triggers),
  creates: byKey(creates),
};
