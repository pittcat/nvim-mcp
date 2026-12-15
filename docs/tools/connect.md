Connect to Neovim via Unix socket or named pipe

- Cache the `connection_id` returned upon successful connection for future use
- Pass `expected: {pid, servername}` to verify the instance before binding; a mismatch is rejected without replacing the current connection
