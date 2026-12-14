---
title: Notifier
parent: Plugins
nav_order: 18
---

# Notifier

Notifier forwards PeckBoard lifecycle events to channels you already watch: [ntfy](https://ntfy.sh/), Telegram, Discord, and generic webhooks. It is purely reactive — no page, no tools — configure a channel in its settings and the events start arriving.

Five events are forwarded: a card reaching done, an agent crashing, a card blocked after repeated worker crashes or turns without progress, a project pausing, and a question waiting for your answer. Each maps to a hook the plugin listens on (`card.step.after`, `session.agent.ended`, `worker.blocked`, `project.paused`, `question.pending`).

Per channel you supply the usual coordinates — an ntfy server and topic, a Telegram bot token and chat id, a Discord webhook URL, or any webhook endpoint. PeckBoard also has built-in [browser push notifications]({{ "/features.html" | relative_url }}); Notifier is for the channels that reach you when no browser is open.

<details markdown="1">
<summary>Capabilities and reachable hosts</summary>

At install it asks for its own settings, two secrets (the Telegram bot token and the Discord webhook URL), read access to the cards, sessions, questions, and projects its five hooks report on, and outbound HTTP. HTTP reaches only `api.telegram.org`, `discord.com`, `discordapp.com`, and the origins of the ntfy URL and generic webhook URL you set, including LAN and loopback addresses for a self-hosted ntfy. Because the Discord webhook URL is a secret, it cannot name its own host: a webhook on any other host, such as a proxy or `ptb.discord.com`, is refused.

If you do not grant the secrets, the Telegram and Discord channels count as unconfigured and the other channels still deliver. A refused call shows in the plugin's audit log.

</details>
