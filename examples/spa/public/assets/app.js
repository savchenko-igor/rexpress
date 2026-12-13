const main = document.querySelector("main");

function element(tag, text, props = {}) {
  const node = Object.assign(document.createElement(tag), props);
  node.textContent = text;
  return node;
}

async function api(path) {
  const res = await fetch(path, { headers: { Accept: "application/json" } });
  return res.ok ? res.json() : null;
}

async function notes() {
  const list = document.createElement("ul");
  for (const note of await api("/api/notes")) {
    list.append(element("li", "")).lastChild.append(element("a", note.title, { href: `/notes/${note.id}` }));
  }
  return [element("h1", "Notes"), list];
}

async function note(id) {
  const found = await api(`/api/notes/${id}`);
  return found ? [element("h1", found.title), element("p", found.text)] : missing();
}

function about() {
  return [element("h1", "About"), element("p", "The pages are drawn by app.js; the server sends index.html.")];
}

function missing() {
  return [element("h1", "Page not found")];
}

async function render() {
  const path = location.pathname;
  const id = path.match(/^\/notes\/(\d+)$/)?.[1];
  const page = path === "/" ? notes() : id ? note(id) : path === "/about" ? about() : missing();
  main.replaceChildren(...(await page));
}

document.addEventListener("click", (event) => {
  const link = event.target.closest("a");
  if (!link || link.origin !== location.origin || event.ctrlKey || event.metaKey || event.shiftKey) {
    return;
  }
  event.preventDefault();
  history.pushState(null, "", link.href);
  render();
});

addEventListener("popstate", render);
render();
