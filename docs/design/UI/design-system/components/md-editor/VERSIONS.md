# md-editor: third-party packages

`bundle/md-editor.js` is built from these packages. Each version is pinned
exactly in `package.json` or resolved in the committed `pnpm-lock.yaml`.
All of them are MIT-licensed.

| Package | Version | Licence | How it is used |
| --- | --- | --- | --- |
| @codemirror/state | 6.7.6 | MIT | direct |
| @codemirror/view | 6.44.2 | MIT | direct |
| @codemirror/commands | 6.11.2 | MIT | direct |
| @codemirror/language | 6.13.1 | MIT | direct |
| @codemirror/streamparser | 6.0.0 | MIT | dependency of @codemirror/language |
| @lezer/markdown | 1.8.3 | MIT | direct |
| @lezer/highlight | 1.2.5 | MIT | direct |
| @lezer/common | 1.5.7 | MIT | dependency of the @codemirror and @lezer packages |
| @lezer/lr | 1.4.13 | MIT | dependency of @codemirror/language |
| style-mod | 4.1.5 | MIT | dependency of @codemirror/view |
| w3c-keyname | 2.2.8 | MIT | dependency of @codemirror/view |
| crelt | 1.0.7 | MIT | dependency of @codemirror/view |
| temml | 0.14.1 | MIT | direct (TeX math as MathML, `src/math.js`) |

Build and test only, never bundled: vite 6.4.3, vitest 4.1.11 and
jsdom 25.0.1 (all MIT).

To update a package, change its pin in `package.json`, then run
`pnpm install`, `pnpm test` and `pnpm build`. Commit the lockfile, the
rebuilt `bundle/` and this table in the same change.
