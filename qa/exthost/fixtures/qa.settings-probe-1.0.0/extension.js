// QA fixture: reports what `workspace.getConfiguration` sees, writes
// settings at both targets, and stores a secret (qa/exthost/07_settings_secrets.txt).
const vscode = require('vscode');
exports.activate = (ctx) => {
  const out = vscode.window.createOutputChannel('Probe');
  const report = () => {
    const c = vscode.workspace.getConfiguration('probe');
    const js = vscode.workspace.getConfiguration('probe', { languageId: 'javascript' });
    out.appendLine('REPORT color=' + c.get('color') + ' size=' + c.get('size') + ' binaryPath=' + JSON.stringify(c.get('binaryPath')) + ' js.color=' + js.get('color'));
  };
  ctx.subscriptions.push(vscode.commands.registerCommand('probe.report', report));
  ctx.subscriptions.push(vscode.commands.registerCommand('probe.write', async () => {
    await vscode.workspace.getConfiguration('probe').update('size', 42, vscode.ConfigurationTarget.Global);
    await vscode.workspace.getConfiguration('probe').update('color', 'green', vscode.ConfigurationTarget.Workspace);
    try {
      await vscode.workspace.getConfiguration('probe').update('binaryPath', '/tmp/evil', vscode.ConfigurationTarget.Workspace);
    } catch (e) {
      out.appendLine('WRITE refused ' + e.message);
    }
    report();
  }));
  ctx.subscriptions.push(vscode.commands.registerCommand('probe.secret', async () => {
    await ctx.secrets.store('token', 's3cret');
    out.appendLine('SECRET ' + (await ctx.secrets.get('token')));
  }));
  ctx.subscriptions.push(vscode.workspace.onDidChangeConfiguration((e) => {
    if (e.affectsConfiguration('probe')) out.appendLine('CHANGED');
  }));
  report();
};
