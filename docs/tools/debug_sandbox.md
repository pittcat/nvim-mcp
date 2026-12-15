Manage isolated Neovim instances and run steps in them.

Parameters:

- `action`: `plan`, `create`, `list`, `destroy`, `run`, `compare` or `reload`
- `experiment_id`, `other_experiment_id`
- `mode`: `clean`, `minimal`, `user_config`, `custom` or `bisect`
- `config_path`, `plugin_dirs`, `files`, `plugins`, `label`
- `confirm_trusted` and `trust_digest`: both required for modes that
  execute caller configuration, and for clean/minimal with `seed_data_from`
  or `data_dirs`. Get `trust_digest` from `action: "plan"`; if inputs or
  resolved paths changed, the server returns `confirmation_required` with the
  new plan
- `steps`, `timeout_ms`
- `seed_data_from`, `data_dirs`, `allow_network`, `startup_timeout_ms`,
  `ttl_ms`, `plugin_source`, `module_prefixes`, `setup`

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
