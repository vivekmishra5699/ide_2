const end = Date.now() + 600; let x = 0;
while (Date.now() < end) x++;
console.log("JSARGV", JSON.stringify(process.argv.slice(2)));
