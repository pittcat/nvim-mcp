# Plugin command failures and effective state

Use this guide when a plugin command exists but fails inside the plugin (for
example a backend or dependency requirement). The command exit or message is
one clue; prove which instance, configuration and runtime value produced it.

## Read messages and source before calling getters

1. **Pin one instance.** If two instances share the project or directory,
   eliminate the ambiguity first with `list_instances`, `inspect_instance` and
   `debug_get_environment`. Report only the confirmed instance's messages,
   configuration and state; never merge evidence across instances.
2. **Get the raw message first.** Call `debug_get_messages` with a small
   `limit` and cite the message record and source. Do not infer a cause from a
   translated summary.
3. **Map the source.** Use `debug_inspect_runtime` and
   `debug_inspect_plugin` to find loaded scripts, cache state, configuration
   candidates and plugin errors. Use `debug_inspect_option` or targeted reads
   to find the override order: default configuration → user configuration →
   runtime cache → value observed at the call. Keep each layer separate and
   say which one actually produced the failing message.
   `diagnose` with `topic: "plugin"` returns discovery/load evidence and, for a
   reviewed adapter only, the default/user/cache/effective layers plus
   dependency state; unknown plugins report all four layers as gaps. Use
   `expand` on an evidence ID and `since_revision` for changes. If the tool is
   absent, keep using `debug_inspect_runtime` and `debug_inspect_plugin`.

4. **Read the getter before calling it.** Inspect the loaded module's source
   and the getter's callers. A getter may call an initializer such as
   `get()` → `load_if_needed()`: a module being loaded does not prove the
   getter is side-effect free. If the source shows initialization, lazy
   loading, install, write or prompt behavior that cannot be proven harmless,
   do not call it; report the static evidence and mark runtime values
   `unknown`.
5. **Query only necessary fields when safe.** Use explicit `format: "json"`,
   a finite `timeout_ms`, and a field allowlist. Never return credentials,
   tokens, full configuration tables or unrelated buffers. If a field cannot be
   obtained without a side effect, report `unknown` and the missing check.

Example message read:

```json
{
  "name": "debug_get_messages",
  "arguments": {
    "connection_id": "<connection_id>",
    "limit": 20
  }
}
```

Example safe field query (`demo_plugin` is a placeholder for the confirmed
plugin name). It does not `require` an unloaded module and returns only the
requested fields plus an explicit observed/unknown marker:

```json
{
  "name": "exec_lua",
  "arguments": {
    "connection_id": "<connection_id>",
    "code": "local loaded = package.loaded['demo_plugin']\nif loaded == nil then\n  return { observed = false, state = 'unknown', reason = 'module_not_loaded' }\nend\nlocal health = type(loaded.health) == 'function' and loaded.health() or loaded.health\nif type(health) ~= 'table' then\n  return { observed = false, state = 'unknown', reason = 'no_health' }\nend\nlocal backend = nil\nif type(health.backend) == 'string' then backend = health.backend end\nlocal dependency_ok = nil\nif type(health.dependency_ok) == 'boolean' then dependency_ok = health.dependency_ok end\nreturn { observed = true, backend = backend, dependency_ok = dependency_ok }",
    "format": "json",
    "timeout_ms": 10000
  }
}
```

## Source, module and side effects

Source visibility, `package.loaded` caches and residual side effects
(autocommands, timers, `vim.schedule` callbacks, `vim.g.loaded_*` guards)
are separate. Reload visible declared files without leftovers; restart a
disposable instance after failed init, new dependencies or setup guards.
Observe callbacks with a fresh marker and bounded reads across
`vim.schedule`/`on_lines`; keep `TextChanged` timing as observation. Never
clear or restart the working instance without `authorized-repair.md`
authorization.

## Report effective state

Separate the layers explicitly, for example:

- **Default** (`inferred` from the plugin source or default table): the
  default backend, without claiming it is active.
- **User override** (`observed` or `inferred` with the file/message source):
  the configured value and where it was set.
- **Runtime cache** (`observed` or `unknown`): a cached value that may differ
  from both; if reading it needs an unsafe getter, say so.
- **Effective backend and dependency** (`observed` only when returned by the
  safe query; otherwise `unknown`): the value and whether the required
  dependency is present.

When layers conflict, list both values and their sources rather than choosing
one silently. Missing messages, an unsupported manager, an unloaded module or
an unsafe getter are `unknown` with the exact read-only check that would close
the gap. Never install, switch a backend, edit configuration or run an
initializer just to make a diagnostic value available; a repair needs the
separate authorization described in `authorized-repair.md`.
