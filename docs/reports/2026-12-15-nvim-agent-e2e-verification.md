# Neovim 配置调试与插件端到端验证实施记录

日期：2026-12-15。对应计划 `docs/plans/2026-12-15-1354-feat-agent-nvim-e2e-workflow-plan.md`。
本文件记录 U0–U7 的实测证据、未验项与 R1–R22 对应关系。

## U0 发布阻塞项复检

| 项 | 复检结论 | 证据 |
| --- | --- | --- |
| F01 暂存写入可能覆盖清单外文件 | 已解决 | `src/skills/install.rs` 使用 `tempfile_in` 独占创建随机暂存文件，`Create` 走 `persist_noclobber`，仅授权的 `Replace` 允许覆盖；`check_parents` 拒绝符号链接/非目录；`create_never_overwrites_a_target_that_appeared_after_plan`、`create_refuses_a_link_that_appeared_after_plan`、`authorized_replace_swaps_the_link_entry_without_following_it` 全部通过（`cargo test --offline --test skills_install`：8 passed）。 |
| F02 两个 Lua Skill 的分发依据 | 已有可核验记录，不阻塞本计划 | `docs/skills/scenarios.md` 记录了来源（维护者提交 `8624d92`）、作者与仓库 `LICENSE` 归属，并注明了 `Cargo.toml` 的 MIT 元数据与 LICENSE 文件的差异需要在 crate 发布前协调。该元数据差异不属于本计划实施范围，保留为发布前待办。 |

U0 结论：两个 P0 均未阻塞本计划，继续实施。当前工作树基线为 `3fb9992`，未发现未提交改动覆盖审查范围；计划文件本身为未跟踪文档。
