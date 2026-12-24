const user = { id: 7, name: "Ada", tags: ["admin", "dev"] };
console.log(user);
for (let i = 0; i < 12; i++) {
  console.log("tick", i);
}
console.warn("low disk", { free: 12 });
console.error("bad thing", new Error("boom"));
fetch("data.json").then((r) => r.json()).then((d) => console.info("loaded", d));
fetch("missing.json");
function explode() {
  throw new TypeError("explode() failed");
}
setTimeout(explode, 50);
Promise.reject(new Error("nobody caught me"));
document.getElementById("b").addEventListener("click", () => {
  console.log("clicked at", Date.now() % 1000);
});
fetch("http://127.0.0.1:9/nothing").catch(() => {});
