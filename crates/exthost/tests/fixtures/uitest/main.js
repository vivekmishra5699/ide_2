// A fixture for the UI extensions contribute: a tree view, a webview view,
// a webview panel, and commands that change what the manifest shows.
const vscode = require('vscode');

exports.activate = function (context) {
  const log = [];
  const data = { roots: ['alpha', 'beta'], children: { alpha: ['a1', 'a2'], a1: ['a1x'] }, labels: {} };
  const parents = { a1: 'alpha', a2: 'alpha', a1x: 'a1' };
  const changed = new vscode.EventEmitter();
  const provider = {
    onDidChangeTreeData: changed.event,
    getChildren(el) {
      return Promise.resolve(el ? data.children[el] || [] : data.roots.slice());
    },
    getTreeItem(el) {
      const kids = data.children[el];
      const state = !kids ? vscode.TreeItemCollapsibleState.None : el === 'alpha' ? vscode.TreeItemCollapsibleState.Expanded : vscode.TreeItemCollapsibleState.Collapsed;
      const item = new vscode.TreeItem(data.labels[el] || el, state);
      item.id = el;
      item.description = 'd-' + el;
      item.tooltip = new vscode.MarkdownString('**' + el + '**');
      item.iconPath = el === 'beta' ? { light: vscode.Uri.file(context.asAbsolutePath('media/beta-light.svg')), dark: vscode.Uri.file(context.asAbsolutePath('media/beta-dark.svg')) } : new vscode.ThemeIcon('symbol-file');
      if (el === 'a2') item.command = { command: 'uitest.leaf', title: 'Leaf', arguments: [el] };
      return item;
    },
    getParent(el) {
      return parents[el];
    },
  };
  const tree = vscode.window.createTreeView('uitest.tree', { treeDataProvider: provider, showCollapseAll: true });
  tree.message = 'hello tree';
  context.subscriptions.push(
    tree,
    tree.onDidExpandElement((e) => log.push('expand:' + e.element)),
    tree.onDidCollapseElement((e) => log.push('collapse:' + e.element)),
    tree.onDidChangeSelection((e) => log.push('select:' + e.selection.join(','))),
    tree.onDidChangeVisibility((e) => log.push('treeVisible:' + e.visible))
  );

  context.subscriptions.push(
    vscode.window.registerWebviewViewProvider('uitest.web', {
      resolveWebviewView(view) {
        view.webview.options = { enableScripts: true };
        view.webview.html = '<p>view</p>';
        view.webview.onDidReceiveMessage((m) => view.webview.postMessage({ got: m }));
        view.webview.postMessage({ hello: 1 });
        view.onDidChangeVisibility(() => log.push('viewVisible:' + view.visible));
        log.push('resolved:' + view.title);
      },
    })
  );

  let panel = null;
  let ready = false;
  context.subscriptions.push(
    vscode.commands.registerCommand('uitest.log', () => log.slice()),
    vscode.commands.registerCommand('uitest.leaf', (arg) => {
      log.push('leaf:' + (arg && arg.from ? arg.from : arg));
    }),
    vscode.commands.registerCommand('uitest.refresh', () => changed.fire()),
    vscode.commands.registerCommand('uitest.rename', () => {
      data.labels.beta = 'BETA';
      changed.fire('beta');
    }),
    vscode.commands.registerCommand('uitest.addRoot', () => {
      data.roots.push('gamma');
      changed.fire(undefined);
    }),
    vscode.commands.registerCommand('uitest.reveal', () => tree.reveal('a1x', { select: true, focus: true })),
    vscode.commands.registerCommand('uitest.flip', () => {
      ready = !ready;
      return vscode.commands.executeCommand('setContext', 'uitest.ready', ready);
    }),
    vscode.commands.registerCommand('uitest.show', async () => {
      await vscode.commands.executeCommand('workbench.view.extension.uitest-box');
      await vscode.commands.executeCommand('uitest.tree.focus');
      await vscode.commands.executeCommand('workbench.action.focusSideBar');
      await vscode.commands.executeCommand('workbench.action.toggleSidebarVisibility');
    }),
    vscode.commands.registerCommand('uitest.openPanel', () => {
      panel = vscode.window.createWebviewPanel('uitest.panel', 'Panel', vscode.ViewColumn.One, { enableScripts: true, localResourceRoots: [context.extensionUri] });
      panel.webview.html = '<p>panel</p>';
      panel.webview.onDidReceiveMessage((m) => panel.webview.postMessage({ echo: m }));
      const mine = panel;
      panel.onDidDispose(() => log.push('panelDisposed'));
      panel.onDidChangeViewState((e) => log.push('panelState:' + e.webviewPanel.active + ',' + e.webviewPanel.visible + ',' + (e.webviewPanel === mine)));
      const uri = panel.webview.asWebviewUri(vscode.Uri.joinPath(context.extensionUri, 'media', 'main file.js'));
      return { uri: uri.toString(), scheme: uri.scheme, csp: panel.webview.cspSource, other: panel.webview.asWebviewUri(vscode.Uri.parse('https://example.com/x')).toString() };
    }),
    vscode.commands.registerCommand('uitest.retitle', () => {
      panel.title = 'Renamed';
      panel.iconPath = vscode.Uri.file(context.asAbsolutePath('media/panel.svg'));
      panel.reveal(vscode.ViewColumn.One, true);
    }),
    vscode.commands.registerCommand('uitest.closePanel', () => panel.dispose())
  );
};
