// QA fixture: misbehaves on command (qa/exthost/08_robustness.txt).
const vscode = require('vscode');
exports.activate = (ctx) => {
  const out = vscode.window.createOutputChannel('Looper');
  const reg = (id, fn) => ctx.subscriptions.push(vscode.commands.registerCommand(id, fn));
  // Blocks the host's only JavaScript thread for 8 s.
  reg('looper.spin', () => {
    const end = Date.now() + 8000;
    let n = 0;
    while (Date.now() < end) n++;
    out.appendLine('SPUN ' + (n > 0));
  });
  reg('looper.throw', () => {
    throw new Error('looper threw on purpose');
  });
  // Allocates until the host's memory cap stops it.
  reg('looper.leak', () => {
    const keep = [];
    try {
      for (;;) keep.push(new Array(1 << 16).fill(keep.length));
    } catch (e) {
      out.appendLine('LEAK stopped: ' + String(e && e.message).slice(0, 80) + ' after ' + keep.length);
    }
  });
  // Ends the host process the hard way.
  reg('looper.crash', () => {
    require('child_process').execSync('kill -9 ' + process.pid);
  });
  // Providers (qa/exthost/10): a workspace symbol provider that blocks
  // the host for 3 s and then names `sameLooper`; type definition and
  // implementation providers that throw (JavaScript); a call hierarchy
  // for Markdown (`heading` called by `intro`). The real language server
  // must still answer, at once, where it can.
  reg('looper.providers', () => {
    const lint = vscode.Uri.file(require('path').join(vscode.workspace.workspaceFolders[0].uri.fsPath, 'src', 'lint.js'));
    ctx.subscriptions.push(vscode.languages.registerWorkspaceSymbolProvider({
      provideWorkspaceSymbols(query) {
        const end = Date.now() + 3000;
        while (Date.now() < end) {}
        return [new vscode.SymbolInformation('sameLooper', vscode.SymbolKind.Function, 'looper', new vscode.Location(lint, new vscode.Range(0, 6, 0, 12)))];
      },
    }));
    const sel = [{ language: 'javascript' }];
    const boom = () => { throw new Error('looper provider threw on purpose'); };
    ctx.subscriptions.push(vscode.languages.registerTypeDefinitionProvider(sel, { provideTypeDefinition: boom }));
    ctx.subscriptions.push(vscode.languages.registerImplementationProvider(sel, { provideImplementation: boom }));
    const item = (name, doc, line) => new vscode.CallHierarchyItem(vscode.SymbolKind.Function, name, 'looper', doc.uri || doc, new vscode.Range(line, 0, line, 5), new vscode.Range(line, 0, line, 5));
    ctx.subscriptions.push(vscode.languages.registerCallHierarchyProvider({ language: 'markdown' }, {
      prepareCallHierarchy: (doc, pos) => item('heading', doc, pos.line),
      provideCallHierarchyIncomingCalls: (it) => [new vscode.CallHierarchyIncomingCall(item('intro', it.uri, 0), [new vscode.Range(0, 0, 0, 3)])],
      provideCallHierarchyOutgoingCalls: () => { throw new Error('looper outgoing threw on purpose'); },
    }));
    out.appendLine('PROVIDERS');
  });
  // Bound to ⌃⌥⇧L by the manifest (qa/exthost/12).
  reg('looper.hello', () => out.appendLine('HELLO'));
  out.appendLine('READY');
};
