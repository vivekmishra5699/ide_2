const vscode = require('vscode');
exports.activate = function (context) {
  const panel = vscode.window.createWebviewPanel('demo', 'Demo', vscode.ViewColumn.One, {});
  panel.webview.html = '<b>hi</b>';
  context.subscriptions.push(vscode.window.registerTreeDataProvider('demoTree', { getChildren: () => [], getTreeItem: (x) => x }));
  // An API class this host has never heard of must not stop the extension.
  const odd = new vscode.SomethingBrandNew('x');
  vscode.workspace.registerSomethingFuture({});
  return { loaded: !!odd };
};
