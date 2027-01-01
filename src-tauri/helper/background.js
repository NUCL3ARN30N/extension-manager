// Turns extensions on and off for the Extension Manager app. The app sends the IDs of the
// extensions in its list and what was switched there; only those are read or changed.
const HOST = "org.genius_space.extension_manager";

let port = null;
let watched = [];
let queue = Promise.resolve();

// One after the other, because each step reads and writes the same stored values
function enqueue(task) {
  queue = queue.then(task).catch(console.error);
}

async function profileId() {
  let { profile } = await chrome.storage.local.get("profile");
  if (!profile) {
    profile = crypto.randomUUID();
    await chrome.storage.local.set({ profile });
  }
  return profile;
}

const find = (id) => chrome.management.get(id).catch(() => null);

async function report() {
  const { applied = {}, errors = {} } = await chrome.storage.local.get(["applied", "errors"]);
  const states = {};
  for (const id of watched) {
    const extension = await find(id);
    if (!extension) continue;
    const error = extension.enabled ? null : errors[id] ?? null;
    states[id] = { enabled: extension.enabled, applied: applied[id] ?? 0, error };
  }
  const profile = await profileId();
  port?.postMessage({ profile, states });
}

async function apply({ watch, switches }) {
  watched = watch.filter((id) => id !== chrome.runtime.id);
  const { applied = {}, errors = {} } = await chrome.storage.local.get(["applied", "errors"]);
  for (const id of watched) {
    const wanted = switches[id];
    // Each switch counts once, so that changes made in the browser afterwards stay
    if (!wanted || (applied[id] ?? 0) >= wanted.revision || !await find(id)) continue;
    delete errors[id];
    try {
      await chrome.management.setEnabled(id, wanted.on);
    } catch (error) {
      errors[id] = error.message;
    }
    applied[id] = wanted.revision;
  }
  await chrome.storage.local.set({ applied, errors });
  await report();
}

function connect() {
  if (port) return;
  // The open connection also keeps this service worker running
  port = chrome.runtime.connectNative(HOST);
  port.onMessage.addListener((message) => enqueue(() => apply(message)));
  port.onDisconnect.addListener(() => {
    const removed = chrome.runtime.lastError?.message.includes("not found");
    port = null;
    if (!removed) chrome.alarms.create("connect", { delayInMinutes: 1 });
  });
}

for (const event of ["onEnabled", "onDisabled", "onInstalled", "onUninstalled"]) {
  chrome.management[event].addListener(() => enqueue(report));
}
chrome.alarms.onAlarm.addListener(connect);
chrome.runtime.onStartup.addListener(connect);
chrome.runtime.onInstalled.addListener(connect);
// It is never idle, which is what browsers wait for before they install an update
chrome.runtime.onUpdateAvailable.addListener(() => chrome.runtime.reload());
connect();
