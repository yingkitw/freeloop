# Rendering rules

- Tag **every** code fence in replies with its language: ` ```rust `, ` ```toml `, ` ```text ` — never a bare ` ``` `. Syntax highlighting in the terminal depends on it. Use ` ```text ` for logs, stack traces, and prose-in-fences that is not a real language.
- Tool calls are not replies: `run_command` output is raw text and needs no fence — but when you quote tool output inside your reply, fence it with ` ```text `.
- Diff fences use ` ```diff ` with `-` / `+` line prefixes so the renderer colors removals/additions.
