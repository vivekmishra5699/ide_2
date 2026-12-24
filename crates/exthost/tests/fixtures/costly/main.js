// An extension that costs something, for the Resource Meter's accounting:
// it holds data from load time on and burns CPU in each kind of callback
// the host calls (activation, a command, a provider, an event, a timer).
const vscode = require('vscode');

const held = [];
for (let i = 0; i < 200000; i++) held.push({ i, s: 'item ' + i });

function burn(ms) {
  const end = Date.now() + ms;
  let n = 0;
  while (Date.now() < end) n++;
  return n;
}

exports.activate = function (context) {
  burn(20);
  context.subscriptions.push(
    vscode.commands.registerCommand('costly.burn', (ms) => {
      burn(typeof ms === 'number' ? ms : 40);
      return held.length;
    }),
    vscode.languages.registerHoverProvider('plaintext', {
      provideHover() {
        burn(15);
        return new vscode.Hover('costly hover');
      },
    }),
    vscode.workspace.onDidChangeTextDocument(() => burn(10))
  );
  setTimeout(() => burn(10), 30);
};
