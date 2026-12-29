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
`Trusty.xcodeproj`, `Config/Local.xcconfig` and build output are gitignored.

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
