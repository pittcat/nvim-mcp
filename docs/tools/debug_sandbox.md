Manage isolated Neovim instances and run steps in them.

Parameters:

- `action`: `plan`, `create`, `list`, `destroy`, `run`, `compare`,
  `reload`, `list_orphans` or `cleanup_orphan`
- `experiment_id`, `other_experiment_id`
- `mode`: `clean`, `minimal`, `user_config`, `custom` or `bisect`
- `config_path`, `plugin_dirs`, `files`, `plugins`, `label`
- `confirm_trusted` and `trust_digest`: both required for modes that
  execute caller configuration, and for clean/minimal with `seed_data_from`
  or `data_dirs`. Get `trust_digest` from `action: "plan"`; if inputs or
  resolved paths changed, the server returns `confirmation_required` with the
  new plan (including a changed `ttl_ms`, `startup_timeout_ms`, plugin order
  or digest) and creates no process or directory
- `steps`, `timeout_ms`
- `seed_data_from`, `data_dirs`, `allow_network`, `startup_timeout_ms`,
  `ttl_ms`, `plugin_source`, `module_prefixes`, `setup`
- For `cleanup_orphan`: `confirm_cleanup: true`, `candidate_id` and
  `cleanup_digest` from the latest current-session `list_orphans` result

Defaults and limits:

- `startup_timeout_ms`: `60000` ms default, `180000` ms maximum
- `ttl_ms`: `900000` ms default; idle expiry is reported as `expired`
- `allow_network`: `false` by default (best-effort offline environment)
- `data_dirs` are added to the runtimepath in place, not read-only
  (`isolation_not_guaranteed: true`); direct plugins, lazy containers and
  lock-only directories are distinguished, and lock files are aggregated from
  config, seed and data sources before reporting missing names
- `ready` only means the RPC channel is reachable; check messages, `v:errmsg`
  and behavior assertions instead of treating `ready` as a clean start
- Test runs use `timeout_ms` default `120000` ms, maximum `600000` ms
- Responses are bounded to 64 KiB; list pages default to `50`, maximum
  `200` records

Ownership and restart recovery:

- Experiment directories live in a user-private parent (`$TMPDIR/nmcp-<uid>`,
  mode `0700`). Each create atomically writes
  `<private_root>/.nvim-mcp-ownership.json` (outside plugin copies) with
  format version, random sandbox id, session id, service process identity and
  creation time, then adds the child process identity after spawn. The record
  contains no configuration bodies, tokens or trust digests. Normal destroy,
  TTL expiry and transport EOF remove the directory and its record; a partial
  remove keeps the record last so it can be retried.
- `list_orphans` is read-only. It scans the parent and returns each leftover
  directory with `reclaimable`, `reasons` and (only when reclaimable)
  `candidate_id`, a 64-hex `cleanup_digest` bound to this session, the current
  directory identity and the record snapshot, and `digest_expires_in_ms`
  (300000 ms). Missing/invalid records, unknown versions, unknown formats,
  symlinks, mount crossings, live services, live children, reused PIDs,
  unverifiable process identities and incomplete prepared records are
  reported but never given a digest.
- `cleanup_orphan` requires `confirm_cleanup: true`, `candidate_id` and a
  current `cleanup_digest`. It consumes the digest atomically (concurrent
  cleanups succeed at most once), locks the directory exclusively, re-checks
  owner, directory identity, record snapshot, process identities and mount
  boundaries, and deletes relative to opened directory handles without
  following links. It never accepts paths or old experiment ids and never
  kills processes. Active or ambiguous candidates, changed directories or
  records and permission failures return `orphan_cleanup_failed` with the
  preserved objects; restore permissions, relist and retry. Directories
  without a record are for manual inspection.
