(function () {
  const key = "codex-image-theme";
  const button = document.querySelector("[data-theme-toggle]");
  let saved = null;
  try { saved = window.localStorage.getItem(key); } catch (_) { /* Storage can be unavailable in hardened browsers. */ }
  if (saved === "dark" || saved === "light") document.body.dataset.theme = saved;
  if (!button) return;
  const update = function () {
    const dark = document.body.dataset.theme === "dark";
    button.setAttribute("aria-pressed", String(dark));
    button.textContent = dark ? "☀ Light" : "◐ Dark";
  };
  button.addEventListener("click", function () {
    const next = document.body.dataset.theme === "dark" ? "light" : "dark";
    document.body.dataset.theme = next;
    try { window.localStorage.setItem(key, next); } catch (_) { /* The toggle still works for this page view. */ }
    update();
  });
  update();
}());

const example = document.querySelector(".terminal-card .presets");
if (example) {
  const prompts = {
    prism: "Light through a glass prism, gouache",
    coast: "Sailboats in a coral bay, woodcut print",
    forest: "Pine trees in moonlight, indigo ink wash",
  };
  const frame = example.closest(".terminal-card");
  const copy = frame.querySelector(".dry-actions button");
  const buttons = example.querySelectorAll("button");
  buttons.forEach(button => button.addEventListener("click", () => {
    const name = button.dataset.prefix;
    buttons.forEach(item => item.setAttribute("aria-pressed", String(item === button)));
    frame.dataset.scene = name;
    frame.querySelector(".sample-prompt").textContent = prompts[name];
    frame.querySelector(".sample-prefix").textContent = name;
    copy.textContent = "Copy dry run";
  }));
  copy.onclick = async () => {
    const code = frame.querySelector("code");
    const value = code.textContent;
    try {
      await navigator.clipboard.writeText(value);
      if (code.textContent === value) copy.textContent = "Copied";
    } catch { copy.textContent = "Select code to copy"; }
  };
  example.hidden = copy.hidden = false;
}
