Run a test suite in a separate child process using the experiment's XDG
environment and runtimepath.

Parameters:

- `experiment_id`: Experiment created with `debug_sandbox`
- `runner`: `auto` (default), `plenary`, `mini` or `lua`
- `file`: Test file inside the experiment private working directory or a
  plugin directory
- `timeout_ms`: Test budget in milliseconds (default `120000`, maximum
  `600000`)
- `cursor`, `limit`: Paging for the failure list (`limit` default `50`,
  maximum `200`)

Returns structured counts, failure names, failure output snippets, exit code,
timeout/parse flags, a report path in the sandbox private directory and
`page` fields (`page.cursor`, `page.returned`, `page.total`,
`page.next_cursor`). The response is bounded to 64 KiB; the complete report
keeps every failure name and output.

A missing runner returns `error_type: "runner_missing"`.
