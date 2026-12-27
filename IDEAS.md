# This file lists feature ideas that might or might not make it into the SPEC
# If you're an AI agent, do not assume any idea below to be serious (until the user demands so)

- user-provided rules bundled into AGENTS.md, together with based output table format + extended user wishes?
- if sensitive info detected, redact it? ignore the mail?
- Taskbar (top bar) mode only? (only show main UI when user clicks on taskbar icon, or when Agent triggers UI)
- fetch interval and fetch retro: can we support float numbers?
- data/conversations is flat atm, should we organize by 'year'?
- email classification: can we leave it to the user's agent as well?
- conversation_of grows unboundedly in the per-mailbox index, same as the existing seen_message_ids list — fine at MVP scale, but worth a retention policy someday.
