# md-editor: the shared Markdown editor

A CodeMirror 6 Markdown editor that every trusty-* surface shares (#13102). The first consumer is the TA docs
page, `crates/trusty-assistants/prototype/chat/static/docs.html`.

## API

`createMdEditor(host, options)` mounts an editor into `host` and returns a
handle. It does not depend on any UI framework.

| Option | Meaning |
|---|---|
| `value` | Markdown text. `getValue()` returns it byte for byte until it is edited, CRLF, lone CR and mixed line endings included. |
| `onchange(value)` | Called after each edit. |
| `onsave(value)` | `Mod-S` (Cmd-S on macOS, Ctrl-S elsewhere). Fires once per press. |
| `oncancel()` | Escape. |
| `readonly` | Blocks every edit. Select and copy still work. |
| `placeholder` | Text shown while the document is empty. |
| `ariaLabel` | Accessible name of the text area (default `Markdown`). |

The handle has `kind` (`"codemirror"` or `"textarea"`), `getValue()`,
`setValue(text)`, `isDirty()`, `focus()`, `destroy()`, and `view` (the
CodeMirror `EditorView`). `destroy()` can be called more than once. Tab is not
bound, so it still moves focus.

Other exports:

- `createTextareaEditor(host, options)`: a `<textarea>` with the same handle.
- `mountMdEditor(host, options, load)`: awaits `load()`, then mounts
  CodeMirror. A failed load or a throw mounts the textarea instead.
  `src/fallback.js` imports no CodeMirror code, so it still works when the
  bundle does not load.
- `createMdReadView(host, { value, ariaLabel })`: the rendered read view
  (#13233). Tables, task lists, nested lists and code blocks show as HTML
  elements built with `textContent`, so raw HTML in the text stays text.
  Links and images show their label only. The handle has `kind` `"rendered"`,
  and `getValue()` returns `value` byte for byte. Edit with `createMdEditor`.
  TeX math renders as MathML (see `renderMath`).
- `renderMarkdown(element, text)`: the same rendering into an element.
- `renderMath(document, raw, { display })`: one delimited TeX formula
  (`$...$`, `$$...$$`, `\(...\)`, `\[...\]`) as a MathML element, built by
  temml with `createElementNS`; no HTML string is parsed, no font is loaded.
  Invalid TeX answers its source text with the class `md-math-error`.
  `mathSyntax` is the @lezer/markdown extension the read view parses with:
  `\$`, code spans and code fences are never math. This is the one math
  renderer for every surface; there is no TeX engine and no `.tex` typesetting.
- `createLazyViews({ mount, unmount, cap, rootMargin })`: mounts a view
  for each observed element when it comes near the viewport. It keeps at most
  `cap` views (default 40) and destroys the oldest off-screen view first.
- `lineSeparatorOf(text)`: the separator the editor keeps.

`MdEditor.svelte` is a Svelte 5 runes wrapper. It takes the props `value`
(`$bindable`), `onsave`, `oncancel`, `readonly`, `placeholder`, `ariaLabel`,
`load` and `class`, and it exposes `focus()`.

## Mounting it in a second consumer

- **Svelte app with a Vite build:** import `@foundry/md-editor/MdEditor.svelte`
  through the `@foundry` alias, as `crates/trusty-console/ui-search` does for
  `CodeView`. The app's own build then bundles CodeMirror.
- **Page with no build step:** add the bundle URL to that server's
  allow-list, then `import()` it on first use. `docs.html` shows how: a
  `<meta name="md-editor">` URL, which `design_assets.versioned_page` stamps
  with `?v=<hash>`. A rejected import keeps the page's textarea.

## Theme

Every colour and font is a `--trusty-*` token from `../../tokens.css`. The
editor therefore follows `data-theme="dark"`. `src/source.test.js` fails on a
colour literal and on `innerHTML`, `outerHTML` or `insertAdjacentHTML`.

## Build, test, budget

```bash
pnpm install --frozen-lockfile
pnpm test          # vitest run --maxWorkers=4
pnpm build         # vite build, then check-bundle.mjs --stamp
pnpm check:bundle  # freshness and budget, without building
```

`bundle/md-editor.js` is committed. `bundle/source-hash.txt` records the
SHA-256 of the source it was built from. `pnpm check:bundle` fails with
BUNDLE-STALE when the source no longer matches that digest. It fails with
OVER-BUDGET when `gzip -9` of the bundle is over 200 KiB. The command it uses
is `node:zlib` `gzipSync(bytes, { level: 9 })`. CI runs all four commands in
`.github/workflows/assistants-chat-prototype.yml`.

Dependency versions are pinned exactly, and `pnpm-lock.yaml` is committed.
`VERSIONS.md` lists the licences.
