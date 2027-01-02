const $ = id => document.getElementById(id);
const statusLine = $("status");
const badge = $("badge");
// #11239 owner ruling 03:37Z: one Connect click, no code. The worker pairs the profile when needed and asks
// the broker for a standing profile grant; Disconnect revokes it at once. Contract "Popup states".
async function request(message) {
  const reply = await chrome.runtime.sendMessage(message);
  if (!reply?.ok) {
    // A missing reply means the worker predates this popup: the profile still runs an older extension.
    const error = new Error(
      reply?.error || "The Trusty Browser extension is out of date. Reload it at chrome://extensions.",
    );
    if (typeof reply?.reason === "string") error.reason = reply.reason;
    throw error;
  }
  return reply;
}
// Owner ruling Dqw 2026-11-16: a refusal shows the broker's reason code, never a bare "Unauthorized".
// Test: tests/test_activation_dom.py `test_a_refused_connect_shows_the_broker_reason_code`.
// #12436: a refusal with a known remedy names its cause and what to do, still followed by the code.
// Test: tests/js/popup.test.mjs `a parent-not-chrome refusal tells the owner to relaunch Chrome`.
const REMEDIES = {
  host_parent_not_chrome: "Trusty Browser could not confirm this is Google Chrome from /Applications."
    + " If Chrome updated while it was running, relaunch Chrome (quit it, then open it again) and click Connect.",
  // #12436: Test: tests/js/popup.test.mjs `a pending Chrome update says relaunch, then the reason code`.
  host_chrome_update_pending: "Chrome has an update waiting. Relaunch Chrome, then Connect",
};
// #14980: the same commands as the README's Install section, on one line.
// Test: tests/install.rs `the_popup_names_the_install_command_of_the_readme`.
const INSTALL = "cargo install trusty-browser --locked && trusty-browser setup";
function errorMessage(error) {
  if (/native messaging host|enrollment disconnected|BrowserDisconnected/i.test(error.message)) {
    return "Trusty Browser could not reach its local service. To install or repair it, run in Terminal: " + INSTALL;
  }
  if (typeof error.reason === "string" && Object.hasOwn(REMEDIES, error.reason)) {
    return REMEDIES[error.reason] + " (" + error.reason + ")";
  }
  return error.reason ? error.message + " (" + error.reason + ")" : error.message;
}
// Chrome needs permissions.request inside the click, so the popup tracks whether the whole reach is held.
// #12619: the reach is every optional host pattern the manifest declares (https and loopback http), so a
//   profile that held only https://*/* is asked once more at its next Connect.
const reach = () => ({origins:chrome.runtime.getManifest().optional_host_permissions ?? []});
let reachHeld = false;
async function checkReach() {
  try { reachHeld = await chrome.permissions.contains(reach()) === true; } catch { reachHeld = false; }
}
try {
  chrome.permissions.onRemoved?.addListener(() => { reachHeld = false; });
  chrome.permissions.onAdded?.addListener(() => { void checkReach(); });
} catch { /* checkReach still refreshes the state. */ }
function askReach() {
  try { return chrome.permissions.request(reach()).catch(() => false); } catch { return Promise.resolve(false); }
}
const connectButton = $("connect");
// Why: an owner cannot otherwise tell which extension build the profile loaded, or whether it is stale (#12982).
// What: names the running manifest's version_name (its version when there is none). While connected, compares
//   its `+stamp` with the stamp the worker's last handshake received; either one unknown or malformed makes no
//   claim. Text only, never markup.
// Test: tests/js/popup.test.mjs `the popup shows the loaded version_name from the running manifest, connected or not`,
//   `an unknown expected or loaded build makes no claim of current or of a mismatch`.
const STAMP = /^[0-9a-f]{16}$/;
function showBuild(state) {
  const manifest = chrome.runtime.getManifest?.() ?? {};
  const name = typeof manifest.version_name === "string" && manifest.version_name ? manifest.version_name
    : String(manifest.version ?? "");
  $("version").textContent = name ? "Extension " + name : "";
  const loaded = typeof manifest.version_name === "string" && manifest.version_name.includes("+")
    ? manifest.version_name.split("+").pop() : null;
  const expected = state?.expected_assets;
  const known = !!state?.connected && STAMP.test(loaded ?? "") && typeof expected === "string" && STAMP.test(expected);
  const build = $("build");
  build.hidden = !known;
  build.textContent = !known ? ""
    : loaded === expected ? "This is the build the Trusty Browser service expects."
    : "Out of date: this profile runs build " + loaded + ", but the Trusty Browser service expects build "
      + expected + ". Reload the extension at chrome://extensions.";
}
// #12838: the header badge is the popup's one connection indicator, so the status line carries errors only.
function render(state) {
  showBuild(state); // #12982
  $("retry").hidden = true;
  $("offline").hidden = !!state.connected;
  $("online").hidden = !state.connected;
  badge.hidden = false;
  badge.textContent = state.connected ? "Connected" : "Not connected";
  badge.className = state.connected ? "badge" : "badge off";
  $("connected-email").textContent = state.connected ? state.email : "";
  connectButton.disabled = false;
}
// Why: the popup opens on the worker's state, including a pairing that failed without a refusal (#11529).
// What: asks the worker for `status` and renders it; a `pairing_error` string goes to the status line as text.
// Test: tests/js/popup.test.mjs `a pairing that failed without a refusal is shown in the status line`.
async function load() {
  try {
    const state = await request({type:"status"});
    await checkReach();
    render(state);
    // #11529: a pairing that timed out or closed without a refusal is shown, never silent.
    if (typeof state.pairing_error === "string" && state.pairing_error) statusLine.textContent = state.pairing_error;
    return state;
  } catch (error) {
    $("offline").hidden = $("online").hidden = badge.hidden = true;
    $("retry").hidden = false;
    showBuild(null); // #12982: the loaded version shows even when the worker did not answer.
    statusLine.textContent = errorMessage(error);
    return null;
  }
}
// Why: the ruling's single gesture must pair, get host access and create the grant (#11239).
// What: requests the whole reach inside the click when any of it is absent (it needs the gesture), then sends
//   `connect`. The connected badge shows only after the worker answered ok; any failure leaves Connect showing.
// Test: tests/test_activation_dom.py `test_connect_is_one_click_and_disconnect_revokes_at_once`,
//   `test_a_connect_whose_grant_creation_fails_does_not_show_connected`; tests/js/popup.test.mjs
//   `Connect in a profile that held only https reaches loopback http and no other http`,
//   `Connect from a disconnected popup swaps to Disconnect alone, and only the badge says Connected`.
connectButton.addEventListener("click", () => {
  const permission = reachHeld ? Promise.resolve(true) : askReach();
  connectButton.disabled = true;
  statusLine.textContent = "";
  void (async () => {
    try {
      if (!await permission) throw new Error("Connect needs access to your sites. Click Connect and allow it.");
      reachHeld = true;
      await request({type:"connect"});
      await load();
    } catch (error) {
      render({connected:null});
      // #11529: a Connect that waited in vain for the acknowledgement shows the pairing failure when the
      //   service still answers `status` with one; a service that does not answer keeps the unreachable text.
      // Test: tests/js/popup.test.mjs `Connect while pairing keeps failing shows the pairing failure, not an unreachable service`.
      const state = error.message === "BrowserDisconnected"
        ? await request({type:"status"}).catch(() => null) : null;
      statusLine.textContent = typeof state?.pairing_error === "string" && state.pairing_error
        ? state.pairing_error : errorMessage(error);
    }
  })();
});
// Test: tests/js/popup.test.mjs `Disconnect sends revoke_grants and swaps to Connect alone with a Not connected badge`.
$("disconnect").addEventListener("click", async () => {
  $("disconnect").disabled = true;
  statusLine.textContent = "";
  try {
    await request({type:"revoke_grants"});
    render({connected:null});
  } catch (error) { statusLine.textContent = errorMessage(error); }
  finally { $("disconnect").disabled = false; }
});
$("retry").addEventListener("click", () => { statusLine.textContent = ""; void load(); });
// Why: the owner opens the Architect side panel and its tab group in one click (#13300).
// What: the active tab is read at popup load, because chrome.sidePanel.open needs this click's user gesture and
//   any await before it loses the gesture. The click enables the panel for that tab only, opens it, and asks
//   the worker to put the tab in the "Architect" group, all before the first await.
// Test: tests/js/architect_panel.test.mjs `Open Architect enables and opens the panel in the click, then groups the tab`.
const architectButton = $("open-architect");
let architectTab = null;
void Promise.resolve(chrome.tabs?.query({active:true, currentWindow:true})).then(([tab] = []) => {
  architectTab = Number.isInteger(tab?.id) ? tab.id : null;
  architectButton.disabled = architectTab === null || typeof chrome.sidePanel?.open !== "function";
}, () => {});
architectButton.addEventListener("click", () => {
  if (architectTab === null) return;
  const tabId = architectTab;
  const steps = [chrome.sidePanel.setOptions({tabId, path:"architect_panel.html", enabled:true}),
    chrome.sidePanel.open({tabId}), chrome.runtime.sendMessage({type:"architect_group", tab:tabId})];
  void Promise.all(steps).catch(error => {
    statusLine.textContent = "Could not open the Architect panel: " + (error?.message || "unknown error");
  });
});
void load();
