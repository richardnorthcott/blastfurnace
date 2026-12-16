// SPDX-License-Identifier: AGPL-3.0-or-later
// Sends the selection (or the file) to Blastfurnace through the `blastfurnace` command.
const vscode = require('vscode');
const { execFile } = require('child_process');
const path = require('path');

function share(args) {
  const bin = vscode.workspace.getConfiguration('blastfurnace').get('path') || 'blastfurnace';
  return new Promise((resolve, reject) => {
    execFile(bin, ['share', ...args], (err, stdout) => {
      let out = {};
      try { out = JSON.parse(stdout); } catch (_) {}
      if (err || out.ok !== true) reject(new Error(out.error || (err && err.message) || 'blastfurnace failed'));
      else resolve(out.result);
    });
  });
}

function selectionArgs(editor) {
  const doc = editor.document;
  const sel = editor.selection;
  const text = sel.isEmpty ? doc.getText() : doc.getText(sel);
  const name = path.basename(doc.fileName);
  const where = sel.isEmpty ? '' : `Lines ${sel.start.line + 1}–${sel.end.line + 1} of ${vscode.workspace.asRelativePath(doc.fileName)}`;
  const args = [`text=${text}`, `name=${name}`];
  if (where) args.push(`note=${where}`);
  return args;
}

async function run(extra) {
  const editor = vscode.window.activeTextEditor;
  if (!editor) return;
  try {
    const r = await share([...selectionArgs(editor), ...extra]);
    vscode.window.showInformationMessage(`Sent to Blastfurnace (${r.post}).`);
  } catch (e) {
    vscode.window.showErrorMessage(`Blastfurnace: ${e.message}`);
  }
}

function activate(context) {
  context.subscriptions.push(
    vscode.commands.registerCommand('blastfurnace.sendSelection', () => run([])),
    vscode.commands.registerCommand('blastfurnace.sendSelectionTo', async () => {
      const post = await vscode.window.showInputBox({ prompt: 'Post id (Copy Link in your app gives blastfurnace://post/p_…)' });
      if (post) run([`post=${post.replace('blastfurnace://post/', '')}`]);
    }),
    vscode.commands.registerCommand('blastfurnace.newPost', async () => {
      const space = await vscode.window.showInputBox({ prompt: 'Space id (blastfurnace spaces lists them)' });
      if (!space) return;
      const title = await vscode.window.showInputBox({ prompt: 'Title' });
      run([`space=${space}`, ...(title ? [`title=${title}`] : [])]);
    }),
  );
}

module.exports = { activate, deactivate() {} };
