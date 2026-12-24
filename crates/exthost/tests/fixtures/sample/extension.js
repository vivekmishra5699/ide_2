// A small extension written for the host's tests: it touches each part of
// the API a typical extension uses.
const vscode = require('vscode');
const fs = require('fs');
const util = require('./lib/util');

function findMarkers(document) {
  const marker = vscode.workspace.getConfiguration('sample').get('marker');
  const out = [];
  for (let line = 0; line < document.lineCount; line++) {
    const text = document.lineAt(line).text;
    let at = text.indexOf(marker);
    while (at !== -1) {
      out.push(new vscode.Range(line, at, line, at + marker.length));
      at = text.indexOf(marker, at + marker.length);
    }
  }
  return out;
}

exports.activate = async function (context) {
  const log = vscode.window.createOutputChannel('Sample');
  log.appendLine('activating ' + context.extension.id + ' in ' + util.base(context.extensionPath));
  console.log('console from sample');

  const runs = (context.globalState.get('runs', 0) || 0) + 1;
  await context.globalState.update('runs', runs);

  const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 10);
  status.text = '$(check) sample ' + util.tiny.double(21);
  status.tooltip = 'Sample status';
  status.command = { command: 'sample.report', title: 'Report', arguments: [{ from: 'status', uri: vscode.Uri.file('/tmp/x') }] };
  status.show();
  context.subscriptions.push(status, log);

  const diagnostics = vscode.languages.createDiagnosticCollection('sample');
  const decoration = vscode.window.createTextEditorDecorationType({
    backgroundColor: new vscode.ThemeColor('editorWarning.background'),
    after: { contentText: ' <- marker', color: '#ff8800' },
  });
  context.subscriptions.push(diagnostics, decoration);
  const refresh = (document) => {
    if (document.languageId !== 'plaintext') return;
    const ranges = findMarkers(document);
    diagnostics.set(document.uri, ranges.map((r) => {
      const d = new vscode.Diagnostic(r, 'Marker found', vscode.DiagnosticSeverity.Warning);
      d.code = 'marker';
      return d;
    }));
    for (const editor of vscode.window.visibleTextEditors) if (editor.document === document) editor.setDecorations(decoration, ranges);
  };
  vscode.workspace.textDocuments.forEach(refresh);
  context.subscriptions.push(
    vscode.workspace.onDidOpenTextDocument(refresh),
    vscode.workspace.onDidChangeTextDocument((e) => refresh(e.document)),
    vscode.workspace.onDidCloseTextDocument((d) => diagnostics.delete(d.uri)),
    vscode.window.onDidChangeVisibleTextEditors((editors) => editors.forEach((e) => refresh(e.document))),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('sample.marker')) vscode.workspace.textDocuments.forEach(refresh);
      log.appendLine('config changed, greeting=' + vscode.workspace.getConfiguration('sample').get('greeting'));
    })
  );

  context.subscriptions.push(
    vscode.commands.registerCommand('sample.hello', async (name) => {
      const greeting = vscode.workspace.getConfiguration().get('sample.greeting');
      const choice = await vscode.window.showInformationMessage(greeting + ' ' + (name || 'there'), 'Yes', 'No');
      return { choice, runs, nested: vscode.workspace.getConfiguration('sample.nested').depth };
    }),
    vscode.commands.registerCommand('sample.pick', async () => {
      const picked = await vscode.window.showQuickPick([{ label: 'one' }, { label: 'two', description: 'second' }], { placeHolder: 'choose' });
      return picked && picked.label;
    }),
    vscode.commands.registerCommand('sample.input', () => vscode.window.showInputBox({ prompt: 'name?', validateInput: (v) => (v.length < 3 ? 'too short' : undefined) })),
    vscode.commands.registerTextEditorCommand('sample.edit', (editor, edit) => {
      edit.insert(new vscode.Position(0, 0), '// edited\n');
    }),
    vscode.commands.registerCommand('sample.report', async (arg) => {
      const files = await vscode.workspace.findFiles('**/*.txt');
      const editor = vscode.window.activeTextEditor;
      return {
        arg: arg && arg.from,
        argIsUri: !!(arg && arg.uri instanceof vscode.Uri),
        files: files.map((f) => vscode.workspace.asRelativePath(f)).sort(),
        active: editor ? vscode.workspace.asRelativePath(editor.document.uri) : null,
        selection: editor ? [editor.selection.active.line, editor.selection.active.character] : null,
        folder: vscode.workspace.workspaceFolders[0].name,
        diagnostics: editor ? vscode.languages.getDiagnostics(editor.document.uri).map((d) => d.message + '@' + d.range.start.line) : [],
        exists: fs.existsSync(context.extensionPath),
        version: vscode.version,
      };
    })
  );

  context.subscriptions.push(
    vscode.languages.registerCompletionItemProvider('plaintext', {
      provideCompletionItems(document, position) {
        const word = document.getText(document.getWordRangeAtPosition(position) || new vscode.Range(position, position));
        const item = new vscode.CompletionItem('sampleItem', vscode.CompletionItemKind.Function);
        item.insertText = new vscode.SnippetString('sampleItem(${1:arg})');
        item.detail = 'word=' + word;
        const plain = new vscode.CompletionItem('samplePlain');
        return [item, plain];
      },
      resolveCompletionItem(item) {
        item.documentation = new vscode.MarkdownString('**resolved** ' + item.label);
        return item;
      },
    }, '.'),
    vscode.languages.registerHoverProvider({ language: 'plaintext', scheme: 'file' }, {
      provideHover(document, position) {
        const range = document.getWordRangeAtPosition(position);
        return range ? new vscode.Hover(new vscode.MarkdownString('word: `' + document.getText(range) + '`'), range) : undefined;
      },
    }),
    vscode.languages.registerDocumentFormattingEditProvider('plaintext', {
      provideDocumentFormattingEdits(document) {
        const edits = [];
        for (let i = 0; i < document.lineCount; i++) {
          const line = document.lineAt(i);
          const trimmed = line.text.replace(/\s+$/, '');
          if (trimmed.length !== line.text.length) edits.push(vscode.TextEdit.delete(new vscode.Range(i, trimmed.length, i, line.text.length)));
        }
        return edits;
      },
    }),
    vscode.languages.registerCodeActionsProvider('plaintext', {
      provideCodeActions(document, range, ctx) {
        return ctx.diagnostics.filter((d) => d.code === 'marker').map((d) => {
          const action = new vscode.CodeAction('Remove marker', vscode.CodeActionKind.QuickFix);
          action.edit = new vscode.WorkspaceEdit();
          action.edit.delete(document.uri, d.range);
          action.diagnostics = [d];
          return action;
        });
      },
    }, { providedCodeActionKinds: [vscode.CodeActionKind.QuickFix] })
  );
  return { answer: 42 };
};

exports.deactivate = function () {};
