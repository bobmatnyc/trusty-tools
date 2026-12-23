---
title: 'Selftest fixture: indented fences'
slug: tutorial-sandbox-indented
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Fences indented as list items indent them.'
kind: tutorial
status: draft
order: 8
---

## 1. A Fence Inside a List Item

1. Write a file with a here-document:

   ```bash
   cat <<EOF
   heredoc-line
   EOF
   echo indented-ok
   ```

## 2. A Fence Indented Two Spaces

  ```bash
  echo two-space-ok
  ```
