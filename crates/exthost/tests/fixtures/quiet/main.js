// An extension that does next to nothing (the Resource Meter's baseline).
const vscode = require('vscode');
exports.activate = function (context) {
  context.subscriptions.push(vscode.commands.registerCommand('quiet.hello', () => 'hello'));
};
