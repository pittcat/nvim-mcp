pub mod catalog;
pub mod install;

pub const SETUP_GUIDE: &str = include_str!("../../docs/skills/setup.md");

pub const TOP_LEVEL_LONG_HELP: &str = "\
MCP server for Neovim.

Without a subcommand the server keeps its existing behavior: stdio by
default, HTTP with --http-port, and the --connect, --log-file and --log-level
options. Management subcommands print their result and exit; they never start
the server or write to the MCP standard output.

Install the bundled agent skills into a directory the client discovers:

  nvim-mcp skills list
  nvim-mcp skills install --dir \"$HOME/.agents/skills\"
  nvim-mcp skills install nvim-debug --dir \"$HOME/.claude/skills\" --dry-run

Show files or run one opt-in client hook event:

  nvim-mcp open --project . README.md
  nvim-mcp hook --project .

Register the server with a client (the program never runs these commands):

  codex mcp add nvim -- nvim-mcp --connect auto
  claude mcp add --transport stdio --scope local nvim -- nvim-mcp --connect auto

See `nvim-mcp skills install --help` for file operations and
`nvim-mcp setup --help` (or `nvim-mcp setup`) for the offline guide covering
Neovim, Codex, Claude Code, connection verification and troubleshooting.";

pub const SKILLS_LONG_HELP: &str = "\
List and install the nine agent skills embedded in this binary.

The same resources work offline: listing, previewing and installing do not
need the source tree, the network, Python or Neovim. The two Lua skills
include a Python preflight script that needs Python 3 when it is run.

  nvim-mcp skills list
  nvim-mcp skills install [NAME...] --dir DIR [--dry-run] [--force]";

pub const INSTALL_AFTER_HELP: &str = "\
Examples:

  nvim-mcp skills install --dir \"$HOME/.agents/skills\"
  nvim-mcp skills install nvim-debug --dir \"./my skills\"
  nvim-mcp skills install nvim-debug nvim-context --dir ./skills --dry-run
  nvim-mcp skills install nvim-debug --dir ./skills --force

Each entry is written as DIR/<name>/SKILL.md plus its references. Omit the
names to install all nine. A preview writes nothing. Different content blocks
the whole batch unless --force is given; --force replaces only same-named
regular files of the selected skills and preserves extra files.

A custom directory is allowed, but the client must be able to discover it.
Check the Codex and Claude Code skill discovery directories before choosing a
location. The program never edits client configuration.";
