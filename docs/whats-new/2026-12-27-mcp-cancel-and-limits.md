### AI agents: cancelling and oversized requests
- Cancelling an agent's request that is still waiting behind an export now stops it from running.
- The MCP server refuses an overlong or unreadable request with an error and keeps the session, instead of holding any amount of input or ending.
