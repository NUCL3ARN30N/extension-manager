const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const BROWSERS = { chromium: "Chromium", firefox: "Firefox" };

let state;
let busy = false;

function el(tag, props = {}, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter((child) => child != null));
  return node;
}

const symbol = (name) => {
  const node = el("span", { className: "msr", textContent: name });
  node.ariaHidden = "true";
  return node;
};

function button(style, label, onclick, icon) {
  return el("button", { className: `btn ripple ${style}`, type: "button", onclick }, icon && symbol(icon), el("span", { textContent: label }));
}

function iconButton(icon, label, onclick) {
  return el("button", { className: "icon-btn", type: "button", title: label, ariaLabel: label, onclick }, symbol(icon));
}

let toastTimer;
function toast(text, duration = 3000) {
  $("toast").textContent = text;
  $("toast").classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $("toast").classList.remove("show"), duration);
}

const errorText = (error) => error?.code ? t("error_" + error.code, error.detail) : String(error);

/* Runs a command that returns the new state. Returns whether it worked. */
async function run(command, args) {
  if (busy) return false;
  setBusy(true);
  try {
    state = await invoke(command, args);
    return true;
  } catch (error) {
    toast(errorText(error), 7000);
    // A failed update may still have changed something
    state = await invoke("state");
    return false;
  } finally {
    setBusy(false);
    render();
  }
}

function setBusy(value) {
  busy = value;
  document.body.ariaBusy = String(value);
  for (const node of document.querySelectorAll("#main .btn, #settings .btn, #settings input")) node.disabled = value;
}

async function call(command, args) {
  try {
    await invoke(command, args);
  } catch (error) {
    toast(errorText(error), 7000);
  }
}

/* ---- Extensions ---- */

function render() {
  const { extensions, settings } = state;
  $("list").replaceChildren(...extensions.map(card));
  $("empty").hidden = extensions.length > 0;
  $("bar").hidden = !extensions.length;
  $("lastCheck").textContent = state.last_check
    ? t("lastCheck", new Date(state.last_check * 1000).toLocaleString(language, { dateStyle: "medium", timeStyle: "short" }))
    : t("neverChecked");

  const newVersion = state.app_update;
  $("appUpdate").hidden = !newVersion;
  $("version").textContent = t("version", state.version);
  $("appStatus").textContent = newVersion ? t("install", newVersion) : t("appCurrent");
  $("appStatus").className = newVersion ? "new" : "";
  $("appUpdate").querySelector("small").textContent = newVersion ? t("install", newVersion) : "";
  $("checkApp").textContent = t(newVersion ? "update" : "check");

  $("storage").textContent = settings.storage;
  for (const input of document.querySelectorAll("#settings input")) {
    if (input.type === "radio") input.checked = Number(input.value) === settings.interval;
    else input.checked = settings[input.name];
  }
}

function card(extension) {
  const { repo, name, icon, packages, updates, error } = extension;
  const shown = Object.keys(BROWSERS).filter((browser) => state.settings[browser]);
  const hasUpdate = shown.some((browser) => updates[browser]);
  return el("section", { className: "card" },
    el("div", { className: "head" },
      icon ? el("img", { src: icon, alt: "" }) : el("span", { className: "placeholder" }, symbol("extension")),
      el("div", {}, el("h2", { textContent: name, title: extension.description }), el("small", { textContent: repo })),
      hasUpdate ? button("filled small", t("update"), async () => {
        if (await run("update", { repo })) toast(t("updated", name));
      }, "download") : null,
      iconButton("open_in_new", t("releases"), () => call("open_repo", { repo })),
      iconButton("delete", t("remove"), () => confirmRemove(extension))),
    error ? el("p", { className: "error", textContent: errorText(error) }) : null,
    ...shown.filter((browser) => packages[browser] || updates[browser])
      .map((browser) => browserRow(extension, browser, packages[browser], updates[browser])));
}

function browserRow(extension, browser, installed, update) {
  let status, action;
  if (!installed) {
    status = t("install", update);
  } else {
    if (update) status = installed.version === update ? t("newBuild", update) : t("updateTo", update);
    else if (installed.pending) status = t("pending");
    else if (!installed.set_up) status = t("notSetUp");
    else status = t(browser === "firefox" && !installed.signed ? "unsigned" : "ready");

    const open = () => showSteps(extension, browser);
    if (!installed.set_up) action = button("tonal small", t("setUp"), open);
    else if (installed.pending) action = button("tonal small", t("reload"), open);
    else action = iconButton("info", t("help"), open);
  }
  return el("div", { className: "row" },
    el("span", {}, BROWSERS[browser],
      installed ? el("span", { className: "version", textContent: installed.version }) : null,
      el("small", { textContent: status, className: update || installed?.pending ? "new" : "" })),
    action);
}

/* ---- Dialogs ---- */

function showDialog(title, content, actions) {
  $("dialog").replaceChildren(
    el("h2", { textContent: title }), ...content.filter(Boolean),
    el("div", { className: "actions" }, ...actions));
  $("dialog").showModal();
}

const closeDialog = () => $("dialog").close();

function copyable(text, onOpen) {
  return el("div", { className: "copy" },
    el("span", { className: "path", textContent: text }),
    iconButton("content_copy", t("copy"), async () => {
      await navigator.clipboard.writeText(text);
      toast(t("copied"));
    }),
    onOpen ? iconButton("folder_open", t("openFolder"), onOpen) : null);
}

function showSteps(extension, browser) {
  const { repo, name } = extension;
  const { path, signed, pending } = extension.packages[browser];
  const step = (text, extra) => el("li", {}, t(text), extra);
  const file = copyable(path, () => call("reveal", { repo, browser }));
  const note = (text) => el("p", { textContent: t(text) });

  let title, content;
  if (browser === "chromium") {
    const page = step("openPage", copyable("chrome://extensions"));
    title = t(pending ? "reloadTitle" : "setUpTitle", name);
    content = pending
      ? [el("ol", {}, page, step("clickReload"))]
      : [el("ol", {}, page, step("developerMode"), step("loadUnpacked", file)), note("folderNote")];
  } else {
    const launch = el("div", { className: "launch" }, ...state.firefox_browsers.map((firefox) =>
      button("tonal small", t("openIn", firefox.name), () => call("open_in_firefox", { repo, name: firefox.name }), "open_in_new")));
    title = t("firefoxTitle", name);
    content = signed
      ? [note("openFile"), file, launch]
      : [el("ol", {}, step("openPage", copyable("about:debugging#/runtime/this-firefox")), step("loadTemporary", file)),
        note("temporaryNote"), launch];
  }
  showDialog(title, content, [
    button("outlined", t("close"), closeDialog),
    button("filled", t("done"), () => {
      closeDialog();
      run("mark_set_up", { repo, browser });
    }),
  ]);
}

function confirmRemove({ repo, name }) {
  showDialog(t("removeTitle", name), [el("p", { textContent: t("removeNote") })], [
    button("outlined", t("cancel"), closeDialog),
    button("filled", t("remove"), async () => {
      closeDialog();
      if (await run("remove", { repo })) toast(t("removed", name));
    }),
  ]);
}

/* ---- Events ---- */

function showSettings(show) {
  $("main").hidden = show;
  $("settings").hidden = !show;
  $("toggle").firstElementChild.textContent = show ? "arrow_back" : "settings";
  $("toggle").ariaLabel = $("toggle").title = t(show ? "back" : "settings");
  scrollTo(0, 0);
}
$("toggle").addEventListener("click", () => showSettings($("settings").hidden));

$("add").addEventListener("submit", async (event) => {
  event.preventDefault();
  const known = new Set(state.extensions.map((extension) => extension.repo));
  if (await run("add", { input: $("repo").value })) {
    $("repo").value = "";
    toast(t("added", state.extensions.find((extension) => !known.has(extension.repo))?.name));
  }
});
$("check").addEventListener("click", () => run("check"));

$("settings").addEventListener("change", ({ target }) => {
  const value = target.type === "radio" ? Number(target.value) : target.checked;
  const settings = { ...state.settings, [target.name]: value };
  // One browser always stays on
  if (!settings.chromium && !settings.firefox) settings[target.name === "chromium" ? "firefox" : "chromium"] = true;
  run("change_settings", { settings });
});

async function updateApp() {
  toast(t("updating"), 300000);
  if (await run("update_app")) $("toast").classList.remove("show");
}
$("appUpdate").querySelector("button").addEventListener("click", updateApp);
$("checkApp").addEventListener("click", async () => {
  if (state.app_update) return updateApp();
  if (await run("check_app") && !state.app_update) toast(t("upToDate"));
});

async function chooseStorage() {
  const before = state.settings.storage;
  if (await run("choose_storage") && state.settings.storage !== before) toast(t("moved"));
}
$("chooseStorage").addEventListener("click", () => {
  if (!state.extensions.length) return chooseStorage();
  showDialog(t("storageQuestion"), [el("p", { textContent: t("storageWarning") })], [
    button("outlined", t("cancel"), closeDialog),
    button("filled", t("choose"), () => { closeDialog(); chooseStorage(); }),
  ]);
});
$("openStorage").addEventListener("click", () => call("open_storage"));

// Results of checks in the background
window.__TAURI__.event.listen("changed", async () => {
  const latest = await invoke("state");
  if (!busy) { state = latest; render(); }
});

(async () => {
  state = await invoke("state");
  language = state.language;
  translatePage();
  showSettings(false);
  render();
})();
