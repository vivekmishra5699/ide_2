// An ES-module extension as bundlers write them: some code is imported,
// some of it calls a `require` made with `createRequire`.
import { createRequire } from 'node:module';
import * as vscode from 'vscode';
const require = createRequire(import.meta.url);
export function activate(context) {
  const same = require('vscode');
  const { twice } = require('./lib.cjs');
  context.subscriptions.push(
    vscode.commands.registerCommand('esmodule.check', () => ({ window: same.window === vscode.window, twice: twice(21), inner: require('./lib.cjs').folders() })),
  );
}
