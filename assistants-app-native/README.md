# assistants-app-native

Native macOS and iPhone client for Trusty Assistants (`ta`), written in Swift.
It is not a cargo workspace member and has no `Cargo.toml`. Tracking issue:
#13125. Window scope: [WORKSPACE-SCOPE.md](WORKSPACE-SCOPE.md).

## Layout

| Path | Contents |
| --- | --- |
| `Sources/TrustyDesktop`, `Tests/TrustyDesktopTests` | macOS app, Swift package `TrustyDesktop` (`Package.swift`) |
| `iPhone/` | iPhone views, assets and tests; built from `project.yml` |
| `BedrockTurn/` | Swift package for Bedrock turns |
| `TrustyVoiceKit/` | Swift package for voice capture, shared with the Trusty Voice app |
| `TrustyVoiceParakeet/` | Swift package for speech recognition with Parakeet on the Mac |
| `TrustyVoice/` | Trusty Voice iPhone app; built from its own `project.yml` |
| `TrustyVoiceMac/` | Mac menu bar app for dictation into the active text field |
| `NativeSession/` | Mac session gateway scripts and `build-app.sh` |
| `Config/` | xcconfig for local signing settings |

## Build

iPhone project (generated, not tracked):

```bash
cp Config/Local.xcconfig.example Config/Local.xcconfig   # set DEVELOPMENT_TEAM
xcodegen generate
```

macOS app bundle:

```bash
export TRUSTY_MAC_SIGN_IDENTITY="Developer ID Application: <name> (<team id>)"
NativeSession/build-app.sh
```

`build-app.sh` exits with an error when `TRUSTY_MAC_SIGN_IDENTITY` is unset.
`build-app.sh --binary <path> --commit <sha>` signs a binary built on another Mac. It needs
`<path>.provenance` beside the binary, in the three-line format at the top of `build-app.sh` (#14911).
`Trusty.xcodeproj`, `Config/Local.xcconfig` and build output are gitignored.

### Install on this Mac, and the way back

`scripts/install-ta-mac-app.sh` puts the build at `/Applications/Trusty Assistants.app`. The first install
after the rename moves an existing `/Applications/Trusty Native.app` there (#14907). It never touches
the other app at `~/Applications/Trusty Assistants.app`.
Quit the app first: the script refuses while it runs and never quits it.

```bash
NativeSession/build-app.sh --install             # build, then install
../scripts/install-ta-mac-app.sh --dry-run       # all checks of the last build, no change
../scripts/install-ta-mac-app.sh                 # install the last build
../scripts/install-ta-mac-app.sh --rollback      # bring the replaced app back
```

- `build-app.sh` records its commit in the app only when the checkout has no
  uncommitted changes and no ignored files among the sources. A changed local
  copy of a fetched dependency is not noticed. The script installs only a commit on `origin/main` with
  green CI. A tested branch build needs `--branch-build <full commit>`; the
  first install on a Mac needs `--first-install`.
- Green CI does not include a build of this Swift app; no CI job compiles it.
- Bundle ID, signing team and both enrollment files must equal the installed ones.
- Only `Contents` is exchanged, in one step. The bundle folder stays, so a Dock
  tile that points to it stays valid.

### Automatic rebuild on this Mac

`scripts/ta-mac-autobuild.sh` runs every 600 s from the LaunchAgent
`scripts/launchd/com.trusty.ta-mac-autobuild.plist` (#14911). It builds each new
`origin/main` revision that changes `assistants-app-native/` once, in a clean
worktree, when load15 is below 16 and a build lease is free. It installs only
through `install-ta-mac-app.sh`. While the app runs, the build stays staged and
installs on the first run after you quit the app. A failed revision is not built
again; one notice goes to the Architect inbox. The script header lists the state
files and environment.
The state directory is always `~/.local/state/ta-mac-autobuild`, where the app reads staged builds; the LaunchAgent sets no variable that moves it.

Render the template once: replace each `__NAME__` placeholder named in its
header comment, save it as
`~/Library/LaunchAgents/com.trusty.ta-mac-autobuild.plist`, and make the state
directory. The build worktree is clean, so it has no `Config/Local.xcconfig`
and builds the neutral `io.trusty.assistants` bundle id; the installer then
refuses it on a Mac whose app was built with local prefixes. When yours was,
set `__LOCAL_XCCONFIG__` (key `TA_AUTOBUILD_LOCAL_XCCONFIG`) to the absolute
path of the `Config/Local.xcconfig` your manual build uses. When that file sets
`TA_PASSKEY_DOMAIN`, also set `__PROVISIONING_PROFILE__` (key
`TRUSTY_MAC_PROVISIONING_PROFILE`) to the app's `.provisionprofile`, as for
`build-app.sh`. Replace either placeholder with an empty string when unused.
Then:

```bash
launchctl bootout gui/$(id -u)/com.trusty.ta-mac-autobuild                                     # off
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.ta-mac-autobuild.plist      # on
```
- The last 3 replaced apps are in `~/.trusty-tools/ta-mac-app-rollback`.
  `--rollback` uses the newest one up and does not keep the app it replaces.
- The chat server, console and gateway are not updated. A newer app can need
  newer ones.

**Dev and Prod** (#14728): the toolbar of the macOS app switches between Dev, the
local service on this Mac, and Prod, the production host over the private network. The
window title names the choice, and the choice is kept across restarts. A switch
locks the session and is refused while a request runs or a draft is unsent.

- The Prod host comes from local config only: set `TA_PROD_HOST` (a host name,
  no `https://`) in the untracked `Config/Local.xcconfig`, and `build-app.sh`
  writes it to the `TAProdHost` Info.plist key. Without it, choosing Prod shows
  that Prod is not configured and the app stays on Dev.
- Prod uses only that origin (`ServiceTarget.prodOrigin(info:)`). A failure,
  such as HTTP 502 or a TLS error, is shown and Dev is not tried.
- To pair, create an invitation on the production host with
  `mobile_gateway.py invite --origin <the Prod URL>`, paste the `trustypair://`
  link in the app and unlock. The Mac makes a Secure Enclave key bound to Touch
  ID, enrolls, and waits until the host approves the device with Touch ID.
  The protocol is the iPhone's (`PairingWire.swift`).
- Prod keeps its caches and drafts in `Trusty Prod` folders and its Keychain
  items under `prod.` service names. Dev keeps the names of earlier builds.
- Prod does not renew its gateway handle yet: after an hour a request gets a
  401 and the app locks, so unlock again.

**Sync contacts** in the settings of the macOS app reads one account of Apple
Contacts: iCloud, or On My Mac without one (`ContactAccount.chosen`). macOS asks
at the first read and ties the answer to the bundle ID and the signing identity,
so a build signed with another identity asks again. `build-app.sh` writes the
needed `NSContactsUsageDescription`. It signs without the hardened runtime; with
`--options runtime` the app also needs the entitlement
`com.apple.security.personal-information.addressbook`. The iPhone and iPad app
has none of this.

Swift package tests: `swift test` in this directory. The macOS app needs Swift 6.2
or newer for `TrustyVoiceParakeet`, and the first build fetches FluidAudio from
GitHub. The speech model itself is downloaded only by a click in the settings.

iPhone tests (`TrustyMobileTests`) run on a simulator, ad-hoc signed. An
unsigned build (`CODE_SIGNING_ALLOWED=NO`) has no keychain entitlement, so the
conversation cache cannot read or write its key and the cache tests fail (#13218).

```bash
xcodegen generate
xcodebuild test -project Trusty.xcodeproj -scheme Trusty \
  -destination 'platform=iOS Simulator,name=iPhone 17' \
  CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY=- CODE_SIGNING_ALLOWED=YES DEVELOPMENT_TEAM=
```
