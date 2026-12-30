Fixed
- `tm pr queue-check --batch` names its scratch repository to git with `--git-dir`. Without it, git refused every batch with "cannot use bare repository", because tm runs git with `safe.bareRepository=explicit` ([#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240))
