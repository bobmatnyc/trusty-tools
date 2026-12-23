# Tutorial format — for the writing project

Internal. This file states what a tutorial file must look like so the site
builds it. It is not published on the site.

A tutorial is an article with `kind: tutorial`. The site lists it on
`/tutorials` and renders it at `/articles/<slug>`. It never appears on the
home page.

## File location and name

- One file per tutorial: `website/src/content/articles/<slug>.md`.
- `<slug>` is lowercase words joined by hyphens, for example
  `first-session.md`. The `slug` field must equal the filename stem, or the
  build fails.
- Tutorials share the folder and the slug namespace with the other articles.
  A slug used twice fails the build.

## Front matter

A flat `key: value` block between two `---` lines, one field per line. Quote
a value that contains a colon. An unknown field fails the build.

| Field     | Required          | Value                                                               |
| --------- | ----------------- | ------------------------------------------------------------------- |
| `title`   | yes               | The tutorial title.                                                 |
| `slug`    | yes               | The filename stem.                                                  |
| `summary` | yes               | One line: what the reader can do at the end. Shown on `/tutorials`. |
| `kind`    | yes               | `tutorial`                                                          |
| `status`  | yes               | `draft` until the owner approves the preview, then `ready`.         |
| `order`   | yes for tutorials | Whole number, `1` for the first. Sets the list position.            |
| `date`    | no                | `YYYY-MM-DD`.                                                       |
| `author`  | no                | Name shown under the title.                                         |

A `draft` renders on preview builds only. Production shows `ready` files only.

```markdown
---
title: 'Your first session'
slug: first-session
summary: 'Start a session, give it one task, and read the result.'
kind: tutorial
status: draft
order: 1
---
```

## Body

1. **Checked-on line.** The first line of the body names the version the
   steps were run against, for example `Checked on tm 1.15.0.` Update it each
   time the steps are re-run.
2. **Before You Start.** A `## Before You Start` section: what the reader
   needs first, such as installed tools and their versions, an earlier
   tutorial, or a folder to work in.
3. **Numbered steps.** One `##` heading per step, numbered, for example
   `## 1. Create the Project`. Each step gives the exact command in a fenced
   block with a language tag:

   ````markdown
   ```bash
   cd ~/projects/demo-notes
   tm init
   ```
   ````

4. **What you see.** After each step, a plain `What you see` line (not a
   heading) and the expected output in a fenced block, trimmed to the lines
   that matter.
5. **Next.** The last line links to the following tutorial by its bare slug:
   `Next: [Search your notes](search-your-notes)`. The last tutorial links
   back to `/tutorials` instead. The following tutorial's file must already
   be in the folder, even as a draft; until it is, link to `/tutorials`.

Rendering rules that fail the build:

- A `#` (h1) heading in the body. The title is the only h1.
- Raw HTML.
- A relative link that names no article. A link to an article that is still
  a draft renders as plain text on production.
- A `[CONFIRM ...]` note in a `ready` file. Notes are for drafts only. Put a
  note in its own paragraph, never inside a fenced block: there it is not
  highlighted in a preview, and the production check does not see it.

## Voice

- Second person: "you run", "you see".
- State what the tool does. No promotion: no "powerful", "seamless", "simply",
  "just".
- One action per step.

## Public text

The site is public. A tutorial must not contain:

- private repository names;
- client or employer names;
- host names, machine names, or IP addresses;
- account names, user names, e-mail addresses, or tokens;
- internal paths, such as a real home directory or a company share.

Every example uses a made-up project, for example `demo-notes` under
`~/projects/`. Replace real output with the same output from the made-up
project before you deliver the file.
