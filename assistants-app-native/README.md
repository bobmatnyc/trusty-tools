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

Swift package tests: `swift test` in this directory.
