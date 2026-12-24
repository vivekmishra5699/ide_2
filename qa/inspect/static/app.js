// A list the page builds itself (not in index.html).
const box = document.getElementById("dynamic");
const ul = document.createElement("ul");
for (const t of ["made", "by", "script"]) {
  const li = document.createElement("li");
  li.textContent = t;
  ul.appendChild(li);
}
box.appendChild(ul);

let n = 0;
document.getElementById("go").addEventListener("click", () => {
  n += 1;
  document.getElementById("n").textContent = String(n);
});

// A custom element whose content is in a shadow root.
customElements.define("fancy-card", class extends HTMLElement {
  connectedCallback() {
    const root = this.attachShadow({ mode: "open" });
    root.innerHTML = "<button part='b'>in a shadow root</button>";
  }
});
