//! [`OpShim`]: a fake `op` for the 1Password tests (#7519).
//!
//! What: a POSIX shell script in its own temp dir, run as `/bin/sh <script>`
//! with both named by absolute path — never found through `PATH`, and no
//! test changes any process-global environment. It keeps items as files
//! (`items/<id>`: title, value, category), appends each call's argv to
//! `calls.log`, its environment to `env.log`, a create's stdin to
//! `stdin.log` and an edit's template to `template.log`, and fails or
//! delays one subcommand on demand. Every scripted failure first echoes the value it
//! holds — stdin to stderr for `create`, the template to stderr for
//! `edit`, every stored value to stdout for `read` and `get` — the worst
//! case for A2.
//! #14103: also `item get` (the full item JSON: `full/<id>` when seeded or
//! last edited, else built from `items/<id>`), `vault list` (`vaults/<id>`:
//! name, type) and `vault create`; their fail/delay names are `get`,
//! `vault-list` and `vault-create`. An edit stores its whole template as
//! `full/<id>` and the `password` field's value as the item's value.
//! [`OpShim::answer`] makes a subcommand print fixed stdout and exit 0.
//! Running through `/bin/sh` avoids `ETXTBSY` when another test thread
//! forks while the script is open for writing.
//!
//! #7519: a test that needs `op` found by path — on a `PATH` value or as a
//! machine `program` pin — uses [`OpShim::install_in`], or [`plant_op`]
//! for an `op` that must never run. Both go through [`install_op`], which
//! waits out `ETXTBSY` before returning.
//! Test: the tests that build one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use super::{OnePasswordBackend, OnePasswordSettings};
// #7519 P3: the install helpers moved to the shared CLI module.
pub(crate) use crate::store::cli::test_shim::{install_script, relative_to_cwd};

/// The fake `op`; `@DIR@` is the shim's directory.
const SCRIPT: &str = r##"L='@DIR@'
printf '%s\n' "$*" >> "$L/calls.log"
env >> "$L/env.log"
printf '%s\n' '--' >> "$L/env.log"
while :; do
  case "$1" in
    --account|--config) shift 2 ;;
    *) break ;;
  esac
done
if [ -f "$L/headless" ] && [ "$OP_SERVICE_ACCOUNT_TOKEN" != "$(cat "$L/headless")" ]; then
  echo '[ERROR] 2026/10/07 12:00:00 You are not currently signed in. Please run `op signin --help` for instructions' >&2
  exit 1
fi
if [ "$1" = read ]; then name=read; elif [ "$1" = vault ]; then name="vault-$2"; else name=$2; fi
if [ -f "$L/delay.$name" ]; then sleep "$(cat "$L/delay.$name")"; fi
if [ -f "$L/fail.$name" ]; then
  case "$name" in
    create) cat >&2 ;;
    edit) for a in "$@"; do if [ -f "$a" ]; then cat "$a" >&2; fi; done ;;
    read|get) for f in "$L"/items/*; do if [ -f "$f" ]; then sed -n 2p "$f"; fi; done ;;
  esac
  cat "$L/fail.$name" >&2
  exit 1
fi
if [ -f "$L/answer.$name" ]; then
  cat "$L/answer.$name"
  exit 0
fi
case "$name" in
  list)
    printf '['
    sep=''
    for f in "$L"/items/*; do
      [ -f "$f" ] || continue
      printf '%s{"id":"%s","title":"%s","version":1,"vault":{"id":"vault7519","name":"trusty/acme/web"},"category":"%s","additional_information":"ainfo"}' \
        "$sep" "${f##*/}" "$(sed -n 1p "$f")" "$(sed -n 3p "$f")"
      sep=','
    done
    printf ']\n' ;;
  create)
    tpl=$(cat)
    printf '%s\n' "$tpl" >> "$L/stdin.log"
    title=$(printf '%s' "$tpl" | sed -n 's/.*"title":"\([^"]*\)".*/\1/p')
    value=$(printf '%s' "$tpl" | sed -n 's/.*"value":"\([^"]*\)".*/\1/p')
    id="new$$"
    printf '%s\n%s\nPASSWORD\n' "$title" "$value" > "$L/items/$id"
    printf '{"id":"%s"}\n' "$id" ;;
  edit)
    id=$3
    tpl=''
    prev=''
    for a in "$@"; do
      if [ "$prev" = --template ]; then tpl=$a; fi
      prev=$a
    done
    if [ ! -f "$L/items/$id" ]; then
      echo "[ERROR] \"$id\" isn't an item in the \"trusty/acme/web\" vault" >&2
      exit 1
    fi
    cat "$tpl" >> "$L/template.log"
    printf '\n' >> "$L/template.log"
    cp "$tpl" "$L/full/$id"
    value=$(tr -d '\n' < "$tpl" | sed -n 's/.*"id":"password"[^}]*"value":"\([^"]*\)".*/\1/p')
    title=$(sed -n 1p "$L/items/$id")
    printf '%s\n%s\nPASSWORD\n' "$title" "$value" > "$L/items/$id" ;;
  get)
    id=$3
    if [ ! -f "$L/items/$id" ]; then
      echo "[ERROR] \"$id\" isn't an item in the \"trusty/acme/web\" vault" >&2
      exit 1
    fi
    if [ -f "$L/full/$id" ]; then
      cat "$L/full/$id"
    else
      printf '{"id":"%s","title":"%s","category":"%s","vault":{"id":"vault7519"},"fields":[{"id":"password","type":"CONCEALED","purpose":"PASSWORD","label":"password","value":"%s"}]}\n' \
        "$id" "$(sed -n 1p "$L/items/$id")" "$(sed -n 3p "$L/items/$id")" "$(sed -n 2p "$L/items/$id")"
    fi ;;
  vault-list)
    printf '['
    sep=''
    for f in "$L"/vaults/*; do
      [ -f "$f" ] || continue
      printf '%s{"id":"%s","name":"%s","type":"%s","content_version":1}' \
        "$sep" "${f##*/}" "$(sed -n 1p "$f")" "$(sed -n 2p "$f")"
      sep=','
    done
    printf ']\n' ;;
  vault-create)
    if [ -f "$L/refuse.create" ] && [ "$3" = "$(cat "$L/refuse.create")" ]; then
      echo "[ERROR] you do not have permission to create a vault" >&2
      exit 1
    fi
    id="made$(ls "$L/vaults" | wc -l | tr -d ' ')"
    if [ ! -f "$L/hide.create" ]; then
      printf '%s\nUSER_CREATED\n' "$3" > "$L/vaults/$id"
    fi
    printf '{"id":"%s","name":"%s"}\n' "$id" "$3" ;;
  delete)
    id=$3
    if [ ! -f "$L/items/$id" ]; then
      echo "[ERROR] \"$id\" isn't an item" >&2
      exit 1
    fi
    rm "$L/items/$id" ;;
  read)
    ref=$3
    rest=${ref#op://*/}
    id=${rest%%/*}
    if [ ! -f "$L/items/$id" ]; then
      echo "[ERROR] could not read secret '$ref': \"$id\" isn't an item" >&2
      exit 1
    fi
    printf '%s' "$(sed -n 2p "$L/items/$id")" ;;
  *)
    echo "shim: unknown command" >&2
    exit 2 ;;
esac
"##;

/// A fake `op` in its own temp dir.
pub(crate) struct OpShim {
    dir: TempDir,
    script: PathBuf,
}

impl OpShim {
    pub(crate) fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let script = dir.path().join("op.sh");
        let body = SCRIPT.replace("@DIR@", &dir.path().display().to_string());
        std::fs::write(&script, body).unwrap();
        std::fs::create_dir(dir.path().join("items")).unwrap();
        // #14103: full item JSON for `item get`, and the account's vaults.
        std::fs::create_dir(dir.path().join("full")).unwrap();
        std::fs::create_dir(dir.path().join("vaults")).unwrap();
        Self { dir, script }
    }

    /// Settings that run this shim, with templates under `template_root`.
    pub(crate) fn settings(&self, template_root: &Path) -> OnePasswordSettings {
        let mut settings = OnePasswordSettings::new(template_root.to_path_buf());
        settings.program = "/bin/sh".into();
        settings.leading_args = vec![self.script.clone().into_os_string()];
        settings.timeout = Duration::from_secs(20);
        settings
    }

    /// This shim as an executable `dir/op`, for a test that finds `op` by path.
    pub(crate) fn install_in(&self, dir: &Path) -> PathBuf {
        install_op(
            dir,
            &format!("exec /bin/sh '{}' \"$@\"", self.script.display()),
        )
    }

    /// A backend over this shim, with templates under `template_root`.
    pub(crate) fn backend(&self, template_root: &Path) -> OnePasswordBackend {
        OnePasswordBackend::new(self.settings(template_root))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    /// Store an item directly, as if made outside this backend.
    pub(crate) fn seed(&self, id: &str, title: &str, value: &str, category: &str) {
        let body = format!("{title}\n{value}\n{category}\n");
        std::fs::write(self.path("items").join(id), body).unwrap();
    }

    /// Store `json` as the full item `op item get <id>` prints (#14103).
    pub(crate) fn seed_full(&self, id: &str, json: &str) {
        std::fs::write(self.path("full").join(id), json).unwrap();
    }

    /// The full item JSON `item get` prints for `id`, as last seeded or edited.
    pub(crate) fn full(&self, id: &str) -> String {
        std::fs::read_to_string(self.path("full").join(id)).unwrap_or_default()
    }

    /// Add a vault named `name` of 1Password type `kind` (#14103).
    pub(crate) fn seed_vault(&self, id: &str, name: &str, kind: &str) {
        std::fs::write(self.path("vaults").join(id), format!("{name}\n{kind}\n")).unwrap();
    }

    /// Every vault's name, sorted.
    pub(crate) fn vault_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.path("vaults"))
            .unwrap()
            .map(|entry| {
                let body = std::fs::read_to_string(entry.unwrap().path()).unwrap();
                body.lines().next().unwrap_or_default().to_string()
            })
            .collect();
        names.sort();
        names
    }

    /// Make `vault create <name>` fail for `name` only.
    pub(crate) fn refuse_create(&self, name: &str) {
        std::fs::write(self.path("refuse.create"), name).unwrap();
    }

    /// Make `vault create` succeed without the vault appearing in a listing.
    pub(crate) fn hide_created(&self) {
        std::fs::write(self.path("hide.create"), "").unwrap();
    }

    /// Make subcommand `op` (`list`, `create`, `edit`, `delete`, `read`,
    /// `get`, `vault-list`, `vault-create`) echo what it holds, print
    /// `stderr`, and exit 1.
    pub(crate) fn fail(&self, op: &str, stderr: &str) {
        std::fs::write(self.path(&format!("fail.{op}")), stderr).unwrap();
    }

    /// Make subcommand `op` print exactly `stdout` and exit 0, standing in
    /// for an `op` that succeeds with empty or malformed output (#14103).
    pub(crate) fn answer(&self, op: &str, stdout: &str) {
        std::fs::write(self.path(&format!("answer.{op}")), stdout).unwrap();
    }

    /// Make subcommand `op` sleep `secs` seconds before it acts (#7524
    /// P2-M1), standing in for a slow network or an unlock prompt.
    pub(crate) fn delay(&self, op: &str, secs: u64) {
        std::fs::write(self.path(&format!("delay.{op}")), secs.to_string()).unwrap();
    }

    /// Answer "not currently signed in" unless the child's
    /// `OP_SERVICE_ACCOUNT_TOKEN` is `token`.
    pub(crate) fn headless(&self, token: &str) {
        std::fs::write(self.path("headless"), token).unwrap();
    }

    /// Each call's argv, one line per call, script path excluded.
    pub(crate) fn calls(&self) -> String {
        self.read("calls.log")
    }

    /// Each call's environment, `--` after each.
    pub(crate) fn env_log(&self) -> String {
        self.read("env.log")
    }

    /// Every create's stdin.
    pub(crate) fn stdin_log(&self) -> String {
        self.read("stdin.log")
    }

    /// Every edit's template file content.
    pub(crate) fn template_log(&self) -> String {
        self.read("template.log")
    }

    /// Whether the shim ever ran.
    pub(crate) fn spawned(&self) -> bool {
        self.path("calls.log").exists()
    }

    /// Every stored item as `(id, title, value)`, sorted by id.
    pub(crate) fn items(&self) -> Vec<(String, String, String)> {
        let mut items: Vec<_> = std::fs::read_dir(self.path("items"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let body = std::fs::read_to_string(entry.path()).unwrap();
                let mut lines = body.lines().map(str::to_string);
                let id = entry.file_name().to_string_lossy().into_owned();
                let title = lines.next().unwrap_or_default();
                (id, title, lines.next().unwrap_or_default())
            })
            .collect();
        items.sort();
        items
    }
}

/// Write `dir/op`, a 0755 `/bin/sh` script running `body`, and return its
/// path; see [`install_script`], which waits out `ETXTBSY`.
pub(crate) fn install_op(dir: &Path, body: &str) -> PathBuf {
    install_script(dir, "op", body)
}

/// A planted `dir/op` that creates `marker` if it ever runs.
pub(crate) fn plant_op(dir: &Path, marker: &Path) -> PathBuf {
    install_op(dir, &format!(": > '{}'\nexit 0", marker.display()))
}
