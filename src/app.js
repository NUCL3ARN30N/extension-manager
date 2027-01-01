const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const BROWSERS = { chromium: "Chromium", firefox: "Firefox" };

const SETUP_HELPS = ["noRelease", "noPackage", "noManifest", "noFolder", "noBranch", "needsBuild"];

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
async function run(command, args, onError = (error) => toast(errorText(error), 7000)) {
  if (busy) return false;
  setBusy(true);
  try {
    state = await invoke(command, args);
    return true;
  } catch (error) {
    onError(error);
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
  for (const node of document.querySelectorAll("#main .btn, #main .switch, #settings .btn, #settings input, #dialog .btn, #dialog input, #dialog select")) node.disabled = value;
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
  $("version").textContent = t("appVersion", state.version);
  $("appStatus").textContent = newVersion ? t("install", newVersion) : t("appCurrent");
  $("appStatus").className = newVersion ? "new" : "";
  $("appUpdate").querySelector("small").textContent = newVersion ? t("install", newVersion) : "";
  $("checkApp").textContent = t(newVersion ? "update" : "check");

  $("helperRow").hidden = !state.can_switch;
  $("helperStatus").textContent = !state.helper ? t("helperNote")
    : state.connected ? t("helperProfiles", state.connected) : t("helperWaiting");

  $("storage").textContent = settings.storage;
  for (const input of document.querySelectorAll("#settings input")) {
    if (input.name === "helper") input.checked = !!state.helper;
    else if (input.type === "radio") input.checked = Number(input.value) === settings.interval;
    else input.checked = settings[input.name];
  }
}

function card(extension) {
  const { repo, name, icon, packages, updates, error } = extension;
  const shown = Object.keys(BROWSERS).filter((browser) => state.settings[browser]);
  const hasUpdate = shown.some((browser) => updates[browser]);
  const off = extension.browser?.profiles && !extension.browser.on && !(shown.includes("firefox") && packages.firefox);
  return el("section", { className: off ? "card off" : "card" },
    el("div", { className: "head" },
      icon ? el("img", { src: icon, alt: "" }) : el("span", { className: "placeholder" }, symbol("extension")),
      el("div", {}, el("h2", { textContent: name, title: extension.description }), el("small", { textContent: repo, title: repo }),
        sourceText(extension.source) ? el("small", { textContent: sourceText(extension.source), title: sourceText(extension.source) }) : null),
      hasUpdate ? button("filled small", t("update"), async () => {
        if (await run("update", { repo })) toast(t("updated", name));
      }, "download") : null,
      iconButton("tune", t("customSetup"), () => showSource(repo, name, extension.source)),
      iconButton("open_in_new", t("releases"), () => call("open_repo", { repo })),
      iconButton("delete", t("remove"), () => confirmRemove(extension))),
    error ? el("p", { className: "error", textContent: errorText(error) }) : null,
    ...shown.filter((browser) => packages[browser] || updates[browser])
      .map((browser) => browserRow(extension, browser, packages[browser], updates[browser])));
}

function sourceText(source) {
  if (source.kind === "folder") return [source.branch, source.path].filter(Boolean).join("/") || t("repositoryFolder");
  if (source.tag) return t("fixedTo", source.tag);
  return source.prerelease ? t("withPrereleases") : "";
}

function browserRow(extension, browser, installed, update) {
  let status, action;
  const fromFolder = extension.source.kind === "folder";
  const direct = browser === "chromium" && extension.direct;
  // What the helper reports from the browser
  const inBrowser = browser === "chromium" ? extension.browser : null;
  const found = inBrowser?.profiles > 0;
  const setUp = installed?.set_up || found;
  if (!installed) {
    status = t(fromFolder ? "newCommit" : "install", update);
  } else {
    if (update && fromFolder) status = t("newCommit", update);
    else if (update) status = installed.version === update ? t("newBuild", update) : t("updateTo", update);
    else if (installed.pending) status = t("pending");
    else if (!setUp) status = t(direct ? "confirmInBrowser" : "notSetUp");
    else if (found && inBrowser.error) status = t("switchFailed");
    else if (found && inBrowser.waiting && !state.connected) status = t("switchLater");
    else if (found && !inBrowser.on) status = t(direct && !installed.set_up ? "confirmInBrowser" : "turnedOff");
    else if (found && !inBrowser.waiting && inBrowser.enabled < inBrowser.profiles) status = t("partlyOn", `${inBrowser.enabled}/${inBrowser.profiles}`);
    else if (!found && inBrowser && state.connected) status = t("notFound");
    else if (direct) status = t("installedDirectly");
    else status = t(browser === "firefox" && !installed.signed ? "unsigned" : "ready");

    const open = () => showSteps(extension, browser);
    if (!setUp) action = button("tonal small", t(direct ? "confirm" : "setUp"), open);
    else if (installed.pending) action = button("tonal small", t("reload"), open);
    else action = iconButton("info", t("help"), open);
  }
  return el("div", { className: "row" },
    el("span", {}, BROWSERS[browser],
      installed ? el("span", { className: "version", textContent: [installed.version, installed.commit].filter(Boolean).join(" · ") }) : null,
      el("small", { textContent: status, className: update || installed?.pending ? "new" : "" })),
    el("div", { className: "side" }, action, installed && setUp && browser === "chromium" ? powerSwitch(extension, found) : null));
}

/* Turns an extension on or off in the browser, or explains what that needs. */
function powerSwitch({ repo, name, browser }, found) {
  if (!state.can_switch || (state.helper && state.connected && !found)) return null;
  if (!state.helper || !found) return iconButton("power_settings_new", t("turnOnOff"), showHelper);
  const input = el("input", { className: "switch", type: "checkbox", checked: browser.on });
  input.setAttribute("role", "switch");
  input.ariaLabel = input.title = t(browser.on ? "turnOff" : "turnOn", name);
  input.addEventListener("change", () => run("set_enabled", { repo, on: input.checked }));
  return input;
}

/* ---- Dialogs ---- */

function showDialog(title, content, actions) {
  delete $("dialog").dataset.waiting;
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

/* The helper extension: first what it is for, then how to enable it. */
function showHelper() {
  const names = state.direct_browsers.join(", ");
  const install = async () => {
    closeDialog();
    if (await run("set_helper", { on: true })) showHelperSteps(!names);
  };
  if (state.helper) return showHelperSteps(!names);
  showDialog(t("helperTitle"), [el("p", { textContent: t("helperIntro") }), el("p", { textContent: t("helperScope") })], [
    button("outlined", t("cancel"), closeDialog),
    button("filled", t("helperInstall"), install),
  ]);
}

function showHelperSteps(byHand) {
  const step = (text, extra) => el("li", {}, text, extra);
  const page = step(t("openPage"), copyable("chrome://extensions"));
  const steps = byHand
    ? [page, step(t("developerMode")), step(t("loadUnpacked"), copyable(state.helper_path, () => call("reveal_helper")))]
    : [step(t("helperAsk", state.direct_browsers.join(", "))), step(t("directEnable")), step(t("directLater"))];
  showDialog(t("helperEnable"), [
    el("ol", {}, ...steps),
    el("p", { textContent: t("helperEveryProfile") }),
    byHand ? null : el("p", {}, t("helperOther"), " ", el("button", {
      className: "link", type: "button", textContent: t("loadByHand"),
      onclick: () => { closeDialog(); showHelperSteps(true); },
    })),
  ], [button("filled", t("close"), closeDialog)]);
  $("dialog").dataset.waiting = state.connected ? "" : "helper";
}

function showSteps(extension, browser) {
  const { repo, name } = extension;
  const { path, signed, pending } = extension.packages[browser];
  const step = (text, extra) => el("li", {}, t(text), extra);
  const file = copyable(path, () => call("reveal", { repo, browser }));
  const note = (text) => el("p", { textContent: t(text) });

  const names = state.direct_browsers.join(", ");
  const link = (label, onclick) => el("button", { className: "link", type: "button", textContent: t(label), onclick });
  const switchDirect = async (on) => {
    closeDialog();
    if (!await run("set_direct", { repo, on })) return;
    showSteps(state.extensions.find((other) => other.repo === repo), browser);
  };

  let title, content;
  if (browser === "chromium" && extension.direct) {
    title = t("directTitle", name);
    content = [
      el("ol", {}, el("li", {}, t("directAsk", names)), el("li", {}, t("directEnable")), el("li", {}, t("directLater"))),
      note("directProfiles"),
      el("p", {}, t("directMissing"), " ", link("installAgain", () => switchDirect(true))),
      el("p", {}, t("directOneProfile"), " ", link("loadByHand", () => switchDirect(false))),
    ];
  } else if (browser === "chromium") {
    const page = step("openPage", copyable("chrome://extensions"));
    title = t(pending ? "reloadTitle" : "setUpTitle", name);
    content = pending
      ? [el("ol", {}, page, step("clickReload"))]
      : [el("ol", {}, page, step("developerMode"), step("loadUnpacked", file)), note("folderNote")];
    content.push(...(names
      ? [el("div", { className: "launch" }, button("tonal small", t("installDirectly", names), () => confirmDirect(extension, switchDirect), "download"))]
      : [note("onlyByHand")]));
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

/* Where an extension comes from. Also adds one that is not in the list yet.
   `unbuilt` is the folder with code that has to be built first. */
function showSource(input, name, source, problem, unbuilt) {
  const known = new Set(state.extensions.map((extension) => extension.repo));
  const isNew = !state.extensions.some((extension) => extension.repo === input);
  const error = el("p", { className: "error", textContent: problem ?? "", hidden: !problem });
  const showError = (reason) => { error.textContent = errorText(reason); error.hidden = false; };
  const labelled = (label, field, note) =>
    el("label", { className: "labelled" }, t(label), field, note ? el("small", { textContent: t(note) }) : null);
  const suggested = (id, value, placeholder) => {
    const list = el("datalist", { id: id + "List" });
    const field = el("input", { className: "field", type: "text", value, placeholder, spellcheck: false, autocomplete: "off" });
    field.setAttribute("list", list.id);
    field.suggest = (values) => list.replaceChildren(...values.map((value) => el("option", { value })));
    return [field, list];
  };

  const folder = source.kind === "folder" ? source : { branch: "", path: "", build: "" };
  const fixed = source.kind === "release" ? source.tag : null;
  const version = el("select", { className: "field" },
    el("option", { value: "newest", textContent: t("newest") }),
    el("option", { value: "prerelease", textContent: t("newestPrerelease") }),
    fixed ? el("option", { value: "tag:" + fixed, textContent: fixed }) : null);
  version.value = fixed ? "tag:" + fixed : source.prerelease ? "prerelease" : "newest";
  const [branch, branches] = suggested("branch", folder.branch, t("defaultBranch"));
  const [path, paths] = suggested("path", folder.path, t("detectFolder"));
  const [build, builds] = suggested("build", folder.build, "npm ci && npm run build");

  const releasePanel = el("div", {}, labelled("version", version, "versionNote"));
  const folderPanel = el("div", {}, branches, paths, builds,
    labelled("branch", branch), labelled("folder", path, "folderHint"), labelled("buildCommand", build, "buildNote"));

  let loaded = {};
  async function load(kind) {
    const key = kind + (kind === "folder" ? branch.value : "");
    if (loaded[key]) return;
    loaded[key] = true;
    try {
      if (kind === "release") {
        for (const { tag, date, prerelease } of await invoke("versions", { input })) {
          if (tag === fixed) continue;
          const day = date ? new Date(date).toLocaleDateString(language, { dateStyle: "medium" }) : "";
          version.append(el("option", { value: "tag:" + tag, textContent: [tag, day, prerelease ? t("prerelease") : ""].filter(Boolean).join(" · ") }));
        }
      } else {
        const found = await invoke("folders", { input, branch: branch.value, path: path.value || unbuilt || "" });
        branch.suggest(found.branches);
        path.suggest(found.folders.filter(Boolean));
        if (found.build) {
          build.placeholder = found.build;
          build.suggest([found.build]);
          // The code has to be built, so offer the usual way. Nothing runs before the button is pressed.
          if (unbuilt != null && !build.value) build.value = found.build;
        }
      }
    } catch (reason) {
      loaded[key] = false;
      if (error.hidden) showError(reason);
    }
  }
  branch.addEventListener("change", () => load("folder"));

  let kind = source.kind;
  function show(next) {
    kind = next;
    releasePanel.hidden = kind !== "release";
    folderPanel.hidden = kind !== "folder";
    load(kind);
  }
  const choice = (value, label) => el("label", {},
    el("input", { type: "radio", name: "source", value, checked: source.kind === value, onchange: () => show(value) }),
    el("span", { textContent: t(label) }));

  showDialog(t(isNew ? "addSetup" : "setupFor", name), [
    el("div", { className: "segmented" }, choice("release", "release"), choice("folder", "repositoryFolder")),
    releasePanel, folderPanel, error,
  ], [
    button("outlined", t("cancel"), closeDialog),
    button("filled", t(isNew ? "add" : "apply"), async (event) => {
      const chosen = kind === "folder"
        ? { kind, branch: branch.value, path: path.value, build: build.value }
        : { kind, prerelease: version.value === "prerelease", tag: version.value.startsWith("tag:") ? version.value.slice(4) : null };
      error.hidden = true;
      const label = event.currentTarget.querySelector("span");
      const before = label.textContent;
      label.textContent = t(kind === "folder" && build.value.trim() ? "building" : "working");
      const worked = await run(isNew ? "add" : "set_source", isNew ? { input, source: chosen } : { repo: input, source: chosen }, showError);
      label.textContent = before;
      if (!worked) return;
      closeDialog();
      if (isNew) $("repo").value = "";
      const added = state.extensions.find((extension) => !known.has(extension.repo));
      toast(isNew ? t("added", added?.name) : t("applied", name));
      if (isNew && added?.direct) showSteps(added, "chromium");
    }),
  ]);
  show(kind);
}

/* An extension that is already loaded becomes a new one for the browser. */
function confirmDirect({ name, packages }, switchDirect) {
  if (!packages.chromium.set_up && !packages.chromium.pending) return switchDirect(true);
  closeDialog();
  showDialog(t("directSwitch", name), [
    el("p", { textContent: t("directWarning") }),
    el("ol", {}, el("li", {}, t("directExport")), el("li", {}, t("directRemoveOld"))),
  ], [
    button("outlined", t("cancel"), closeDialog),
    button("filled", t("installNow"), () => switchDirect(true)),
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
  const input = $("repo").value.trim();
  const worked = await run("add", { input }, (error) => {
    // Another setup may work where the automatic one did not
    if (!SETUP_HELPS.includes(error?.code)) return toast(errorText(error), 7000);
    const [, repo, branch = "", path = ""] = input.match(/([^/]+\/[^/?#]+)(?:\/tree\/([^/?#]+)\/?([^?#]*))?[^/]*$/) ?? [, input];
    const needsBuild = error.code === "needsBuild";
    const kind = branch || needsBuild ? "folder" : "release";
    setTimeout(() => showSource(input, repo, { kind, branch, path: needsBuild ? "" : path, build: "", tag: null, prerelease: false }, errorText(error), needsBuild ? path : undefined));
  });
  if (worked) {
    $("repo").value = "";
    const added = state.extensions.find((extension) => !known.has(extension.repo));
    toast(t("added", added?.name));
    if (added?.direct) showSteps(added, "chromium");
  }
});
$("check").addEventListener("click", () => run("check"));

$("settings").addEventListener("change", ({ target }) => {
  if (target.name === "helper") {
    if (!target.checked) return run("set_helper", { on: false });
    target.checked = false;
    return showHelper();
  }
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
  if (busy) return;
  state = latest;
  render();
  if (state.connected && $("dialog").open && $("dialog").dataset.waiting === "helper") {
    closeDialog();
    toast(t("helperConnected"));
  }
});

(async () => {
  state = await invoke("state");
  language = state.language;
  translatePage();
  showSettings(false);
  render();
})();
