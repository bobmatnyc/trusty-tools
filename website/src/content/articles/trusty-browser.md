---
title: "trusty-browser: Let Agents Use Your Own Chrome"
slug: trusty-browser
summary: "trusty-browser lets local AI agents work in your own signed-in Chrome profile, with one Connect click per profile, a tab lease for each agent and an audit line for every grant and refusal."
kind: feature
status: draft
author: Bob Matsuoka
---

The pages an agent most needs are the ones behind your login. A fresh automated browser has none of your sessions, so you either paste credentials into a script or give up on those pages. Neither is a good trade.

trusty-browser is a local broker that lets AI agents drive your own signed-in Chrome profiles instead. You approve each profile with one click, and everything it does is logged on your machine. It is published on crates.io today. This article covers who it is for, what it does, how to install it, and where it stops.

## Who It Is For

It is for developers who run local agents and want those agents to work in a browser that is already signed in. Web QA on an authenticated app is the obvious case. So is any task where the page you need sits behind a login you would rather not hand over.

It is also for people who care about consent. The design assumes you want to see what an agent was allowed to do, and be able to take that permission back.

## What It Does

A Chrome extension, paired once with each profile, connects to a broker running on your Mac. Agents reach the broker through `trusty-browser-mcp`, a stdio MCP server. Nothing is hosted: the broker listens on private local sockets.

Consent and control come in four parts.

- **One Connect click per profile.** That click creates a standing grant for that profile. You end it by disconnecting, revoking it from the command line, or restarting the browser.
- **A lease on every tab.** An agent leases a tab before it acts on it. One agent controls a tab at a time, and a lease expires 60 seconds after its last use.
- **A pinned page.** A page action pins the document it read. If the page navigates in between, the action is refused instead of landing on the wrong page.
- **An audit line.** The broker writes a line for every grant and refusal. If it cannot write the line, it refuses the action.

The MCP server exposes tools to list tabs, read a page as elements with references, find elements by role or text, click, hover, drag, type, scroll, press keys, select options, navigate, take viewport screenshots and handle uploads and downloads.

## The One Task It Does Best

Doing work in a page you are already signed in to, without giving the agent your password.

An agent attaches to the profile you connected and leases the tab. It reads the page, finds the element it wants by role or name, clicks it and types into it. Each step names an element reference from the last read, so the agent never writes a selector. If the page changed since the read, the action is refused and the agent reads again.

Typing into password and one-time-code fields is refused unless you allow it for that exact site from the extension popup. Page reads do not report the value of those fields either. The agent works in your session but cannot read or fill your credentials by default.

## How to Try It

You need macOS and Google Chrome Stable. Run this outside any Cargo workspace:

```sh
cargo install trusty-browser --locked
trusty-browser install-host
trusty-browser install-service
trusty-browser extension-path
```

`install-host` writes Chrome's native-messaging manifests. `install-service` starts the broker in your login session. `extension-path` prints the extension directory. In each Chrome profile, open `chrome://extensions`, turn on Developer mode, choose **Load unpacked**, and select that directory. Then click **Connect** in the extension popup.

Point your MCP client at the installed `trusty-browser-mcp` binary. `trusty-browser grants` lists what you have connected, and `trusty-browser revoke-grants` removes it.

Always install with `cargo install`. Copying the installed binary to another path gets it killed at its next start on macOS. The install steps also sign the binaries with your Developer ID so the Keychain trusts them across upgrades. `--no-sign` skips that and brings back a Keychain prompt on each upgrade.

The README also describes setting it up through the Architect with the installer and `tm architect`. [CONFIRM: whether that route is live for this release, since the README labels the commands above "the manual route".]

## Limits

- macOS and Google Chrome Stable only.
- The grant covers a profile, not a site. Once connected, an agent can read and act on any https page and any local http page in that profile.
- It has no console or network tools. If you need performance traces or network inspection, another tool fits better.
- It has no model of its own and does no planning. The calling agent decides what to do.
- Uploads need an upload root you name, with at most 10 files and 512 KiB in total.
- Signing needs a Developer ID unless you skip it.

## What Is Coming

[CONFIRM: any milestone-planned trusty-browser work for 2.0.0 or later. The repo roadmap and the facts file do not mention this crate, so nothing is claimed as coming.]

## Where to Go Next

- The crate: [trusty-browser on GitHub](https://github.com/bobmatnyc/trusty-tools/tree/main/crates/trusty-browser)
- The README, with the full tool list and consent model: [README](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-browser/README.md)
- The changelog: [CHANGELOG](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-browser/CHANGELOG.md)

If your agents keep stopping at a login page, connect one profile and try it on a task you would otherwise do by hand.
