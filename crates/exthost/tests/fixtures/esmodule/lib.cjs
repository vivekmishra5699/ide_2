const vscode = require('vscode');
exports.twice = (n) => n * 2;
exports.folders = () => typeof vscode.workspace.getConfiguration;
