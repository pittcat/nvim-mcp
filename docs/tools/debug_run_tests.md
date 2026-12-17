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

Runner trust and diagnostics:

- A missing runner module returns `error_type: "runner_missing"`.
- `mini` is accepted only when the runtimepath-selected
  `lua/mini/test.lua` matches the finite built-in source map: reviewed
  `mini.nvim v0.18.0` (`lua/mini/test.lua`, commit
  `1345d191bb3da9c7b0e977f4387c5761f9bff68d`) and the older reviewed
  `4038466` copy. Unknown, simplified or modified files return
  `error_type: "runner_invalid"` before any test process is started.
- The verified bytes are copied to a private snapshot for the test child.
  The child re-checks that its runtimepath still selects the verified path
  and that the on-disk bytes still match before loading the snapshot, so a
  higher-priority shadowing file or a swap after preflight is rejected as
  `runner_invalid` instead of executing unverified code.
- A run that starts but fails (startup error, load error, timeout, abnormal
  exit) is reported in the run result (`status: "error"` or `"failed"`,
  `reason`, `stderr_tail` and exit code), separate from missing/invalid
  runner errors.
