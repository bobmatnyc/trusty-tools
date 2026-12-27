/*
 * Why: #9067 — a refusal must never render blank. The console relays a
 * server refusal as `{"error": <fixed text>, "kind": <kind>}` only for the 39
 * kinds in its closed table (crates/trusty-console/src/secrets_uds/errors.rs
 * `UPSTREAM_KINDS`); its own refusals carry `error` and no `kind`.
 * What: `KIND_TEXT`, one sentence per upstream kind; `AGENT_HINT`, the one
 * extra line an `agent_use_refused` or `agent_key_denied` gets (Architect P4,
 * #10459); `errorLines(err)`,
 * the lines to show for an error, never empty.
 * Test: `src/lib/kinds.test.js`; `page_kind_texts_cover_every_upstream_kind`
 * in secrets_uds/tests.rs pins the key set to `UPSTREAM_KINDS`.
 */

export const KIND_TEXT = {
  invalid_params: 'The secrets server refused the request as malformed.',
  project_invalid: 'The project is not a usable checkout.',
  project_unresolved: 'The secrets server could not work out the scope of this project.',
  vault_out_of_scope: 'That scope is not one this project may use.',
  invalid_value: 'The value is not one the secrets server can store.',
  not_found: 'The secret was not found.',
  unsupported: 'The backend does not support this operation.',
  unknown_backend: 'The secrets server does not know that backend.',
  backend_failed: 'The backend failed.',
  orphaned_backend_entry: 'The backend holds an entry the index does not list.',
  index_corrupt: 'The secrets index is damaged.',
  index_busy: 'The secrets store is busy. Try again.',
  storage_unavailable: 'The secrets store is not available.',
  config_invalid: 'The secrets configuration is not valid.',
  home_unavailable: 'The secrets server cannot find its home directory.',
  same_backend: 'Copy needs two different backends.',
  agent_use_refused: 'This operation is operator-only for agents.',
  invalid_env_entry: 'An environment entry is not valid.',
  env_resolution_failed: 'An environment entry could not be resolved.',
  dotenv_syntax: 'A .env file has a syntax error.',
  remote_host_unsupported: "The project's remote host is not supported.",
  storage_refused: 'The secrets server refused the storage location.',
  tracked_backend_refused: "The project's tracked config selects a backend only the machine may select.",
  audit_unavailable: 'The audit log cannot be written, so the request was refused.',
  tracked_audit_refused: "The project's tracked config changes an audit setting only the machine may change.",
  tracked_cli_setting_refused: "The project's tracked config sets a CLI setting only the machine may set.",
  cli_not_installed: "The backend's command-line tool is not installed.",
  backend_locked: 'The backend is locked or signed out.',
  file_backend_not_selected: 'The file backend is not selected on this machine.',
  backend_not_enabled: 'The backend is not enabled on this machine.',
  deadline_exceeded: 'The secrets server ran out of time.',
  vault_not_visible: 'That scope is not visible to this caller.',
  backend_timeout: 'The backend did not answer in time.',
  grant_refused: 'The secrets server refused the grant.',
  grant_limit_reached: 'The grant limit was reached.',
  bridge_refused: 'The secrets server refused the console bridge.',
  agent_key_denied: 'The operator denied this key to agents (per-key deny).',
  ticket_refused: 'The secrets server refused a main-thread ticket.',
  remote_refused: 'The secrets server refused a remote-gate call.',
  gate_refused: 'The secrets server refused a caller that is not the remote gate.',
  keychain_access_prompt: 'The Keychain did not answer (a prompt may be open); outcome unknown, verify with tm secrets list.',
  keychain_no_session: 'The secrets server has no macOS login session, so it cannot reach the Keychain; unlock the login keychain or restart it from a GUI terminal.',
  site_not_listed: 'The site is not listed for that key in secrets.header_sites of this account\'s machine config.',
  internal: 'The secrets server failed.',
};

/** The hint an agent refusal adds (Architect P4): no pid, no path. */
export const AGENT_HINT =
  'The console could not map the caller to a person and treated it as an agent.';

/** Text for an HTTP status when a response carried no usable `error`. */
function statusText(status) {
  if (!status) return 'The console could not be reached.';
  return `The console refused the request (HTTP ${status}).`;
}

/**
 * The lines to show for a failed call. Never empty, never blank.
 * @param {{status?: number, kind?: string, error?: string}} err
 * @returns {string[]}
 */
export function errorLines(err) {
  const kind = typeof err?.kind === 'string' ? err.kind : null;
  if (kind && Object.hasOwn(KIND_TEXT, kind)) {
    const agent = kind === 'agent_use_refused' || kind === 'agent_key_denied';
    return agent ? [KIND_TEXT[kind], AGENT_HINT] : [KIND_TEXT[kind]];
  }
  const fixed = typeof err?.error === 'string' && err.error.trim() !== '' ? err.error : null;
  if (fixed) return [kind ? `${fixed} (${kind})` : fixed];
  return [statusText(err?.status)];
}
