---
title: "trusty-browser: Let Agents Use Your Own Chrome"
slug: trusty-browser
summary: "trusty-browser lets local AI agents work in your own signed-in Chrome profile, with one Connect click per profile, a tab lease for each agent and an audit line for every grant and refusal."
kind: feature
status: ready
author: bobmatnyc
---

The pages an agent most needs are the ones behind your login. A fresh automated browser has none of your sessions, so you either paste credentials into a script or give up on those pages. Neither is a good trade.

trusty-browser is a local broker that lets AI agents drive your own signed-in Chrome profiles instead. You approve each profile with one click, and everything it does is logged on your machine. It is for Chrome on macOS. This article covers who it is for, what it does, how to install it, and where it stops.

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

You need macOS, Google Chrome Stable, and a Chrome profile that is signed in to a Google account. With the trusty-tools installer on your Mac, run this in a terminal:

```sh
tctl install trusty-browser
```

It installs the browser, starts the broker in your login session, and opens `trusty-browser setup`. That tells you what to click: open `chrome://extensions`, turn on Developer mode, choose **Load unpacked**, select the folder it names, click **Connect** in the extension popup, and click **Allow** when Chrome asks. It then asks once whether your agents may use the browser. The default is no. At the end it checks that Chrome answers. If you stop on the way, run `trusty-browser setup` to continue.

`trusty-browser grants` lists what you have connected, and `trusty-browser revoke-grants` removes it.

### With an Older Version

If `tctl install --help` does not name `trusty-browser setup`, your `tctl` does not open the setup. Run `trusty-browser setup` yourself. If `trusty-browser setup --help` fails, your trusty-browser has no guided setup. Run these two commands instead:

```sh
trusty-browser install-service --no-sign
trusty-browser extension-path
```

The first starts the broker, and the second prints the folder to select in `chrome://extensions`. Then click **Connect** and **Allow**, and point your MCP client at the installed `trusty-browser-mcp` binary.

Do not copy an installed binary to another path. macOS stops the copy at its next start.

## Limits

- macOS and Google Chrome Stable only.
- The grant covers a profile, not a site. Once connected, an agent can read and act on any https page and any local http page in that profile.
- It has no console or network tools. If you need performance traces or network inspection, another tool fits better.
- It has no model of its own and does no planning. The calling agent decides what to do.
- Uploads need an upload root you name, with at most 10 files and 512 KiB in total.
- Without the release signature on the programs, macOS can ask for your Keychain password after an upgrade.

## What Is Coming

Open fixes are tracked in the [issue tracker](https://github.com/bobmatnyc/trusty-tools/issues), and there is no dated roadmap.

## Where to Go Next

- The crate: [trusty-browser on crates.io](https://crates.io/crates/trusty-browser), and its source [on GitHub](https://github.com/bobmatnyc/trusty-tools/tree/main/crates/trusty-browser)
- The README, with the full tool list and consent model: [README](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-browser/README.md)
- The changelog: [CHANGELOG](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-browser/CHANGELOG.md)

If your agents keep stopping at a login page, connect one profile and try it on a task you would otherwise do by hand.
