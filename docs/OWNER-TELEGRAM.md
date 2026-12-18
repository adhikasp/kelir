# Opt-in ChatGPT plan usage for your own Telegram DMs

Generic channels never use a ChatGPT plan. On a runtime you alone control, you can opt in to
an owner-only Telegram driver with the local flag `--telegram-owner-only USER_ID`, the explicit
`--server telegram`, a unique route `--key`, and `--provider chatgpt`. Configure one trusted
local Telegram bridge and use your own signed-in ChatGPT account. Bind the option to the
owner in verified Telegram metadata; the display name and message text are not proof of identity.

The bridge must populate `meta.user_id` and `meta.chat_id` from authentic Telegram updates.
Both must match your numeric Telegram user ID. Group chats, other users, and messages without
those IDs cannot trigger a request. Owner DM topics use `USER_ID:topic` as the conversation
identifier; each gets its own session and the driver has a separate spool. Other channels should
keep using a separately configured provider. A change in the active ChatGPT registration stops
the driver from using that account until you explicitly start a new driver.

This option is not an OS sandbox. The runtime, bridge, state, and control endpoints must be
under your exclusive control. Do not use a runtime where other users or their agents have
shell access to the same account. Do not forward third-party traffic, use this for hosted
services, or synthesize metadata for chat messages. Use normal OAuth authorization; never
pass tokens over Telegram.
