Manage isolated Neovim instances and run steps in them.

Parameters:

- `action`: `plan`, `create`, `list`, `destroy`, `run`, `compare` or `reload`
- `experiment_id`, `other_experiment_id`
- `mode`: `clean`, `minimal`, `user_config`, `custom` or `bisect`
- `config_path`, `plugin_dirs`, `files`, `plugins`, `label`
- `confirm_trusted` (required for modes that execute caller configuration)
- `steps`, `timeout_ms`
- `seed_data_from`, `data_dirs`, `allow_network`, `startup_timeout_ms`,
  `ttl_ms`, `plugin_source`, `module_prefixes`, `setup`

Defaults and limits:

- `startup_timeout_ms`: `60000` ms default, `180000` ms maximum
- `ttl_ms`: `900000` ms default; idle expiry is reported as `expired`
- `allow_network`: `false` by default (best-effort offline environment)
- Test runs use `timeout_ms` default `120000` ms, maximum `600000` ms
- Responses are bounded to 64 KiB; list pages default to `50`, maximum
  `200` records
