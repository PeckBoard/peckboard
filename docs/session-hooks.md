---
title: Session Hooks
parent: Plugins
nav_order: 1
---

# Session Hooks

A _hook_ is a point where PeckBoard pauses what it is doing and hands the moment to an installed plugin — to observe it, rewrite it, veto it, or own it outright. This page maps every hook onto the life of a session, drawn as a tree: the trunk is the session moving from idle through a turn and back, the shoots are hooks, and several shoots loop back into the trunk rather than ending.

A plugin only receives the hooks its manifest subscribes to, and a manifest that subscribes to a hook must also request the capability that hook's payload needs (the last column of the table at the end of this page); a manifest that does not is rejected.

## The Turn Tree

Everything starts and ends at an idle session. Sending a message grows the tree downward — through message hooks, into the agent's turn, out to plugin tool calls — and every completed turn is a shoot that bends all the way back to the root.

{% raw %}

```mermaid
graph TD
  IDLE([Session idle]):::root
  MB{{session.message.before}}:::hook
  PH[Pre-hatch research session]
  PHA{{session.prehatch.answer}}:::hook
  PHC{{session.prehatch.cancel}}:::hook
  TURN[Agent turn]
  TI{{mcp.tool.invoke}}:::hook
  CORE[Core tool handler]
  QP{{question.pending}}:::hook
  UA{{session.user.answer}}:::hook
  AE{{session.agent.ended}}:::hook

  IDLE -->|you send a message| MB
  MB -->|allow, text may be rewritten| TURN
  MB -->|cancel: a plugin takes the turn| PH
  PH -->|you answer its question card| PHA
  PHA --> TURN
  PH -.->|you cancel the pre-hatch| PHC
  PHC -.->|original message delivered| TURN
  TURN -->|plugin-owned tool| TI
  TURN -->|core tool| CORE
  TI -->|result returned| TURN
  CORE -->|result returned| TURN
  TURN -->|agent asks you something| QP
  QP -->|you answer| UA
  UA --> TURN
  TURN -->|turn ends or crashes| AE
  AE -->|back to the root| IDLE

  classDef hook fill:#fdece7,stroke:#b93000
  classDef root fill:#fff3cf,stroke:#c98d00
```

{% endraw %}

Reading down the trunk: `session.message.before` fires before a plain-text chat message reaches the agent (chat sessions only, never workers) — a plugin may rewrite the text or take the whole turn, which is how [pre-hatcher]({{ "/plugins/pre-hatcher.html" | relative_url }}) works; its question cards come back through `session.prehatch.answer` and `session.prehatch.cancel`, both of which bend back to the trunk by delivering a message. During the turn, a call to a tool a plugin declared is routed to that plugin through `mcp.tool.invoke`; core tools are answered by core and pass no hook. Questions to you fan out through `question.pending`, and when you answer a worker's question, the question and your answer reach `session.user.answer`. When the turn finishes, `session.agent.ended` fires and the tree folds back to the root, idle again.

<details markdown="1">
<summary>Chain hooks, owning hooks, and notifications</summary>

_Chain_ hooks run through every subscribed plugin one after another, in load order: each can allow (optionally with a modified payload), cancel, or skip, and the first cancel ends the chain. `session.message.before`, `session.prehatch.answer`, `session.prehatch.cancel`, and the two `terminal.*` hooks work this way.

Three hooks hand the plugin the _whole operation_: `mcp.tool.invoke` (the plugin's own tool call — core only routes and scopes it) and the two HTTP hooks described below.

Notification hooks — `card.step.after`, `session.agent.ended`, `question.pending`, `session.user.answer`, `worker.blocked`, `project.paused`, `timer.tick`, and `schedule.fire` — ignore the verdict entirely; by the time they fire, the thing has happened, and a plugin failure never fails the operation.

</details>

## Around the Board

A worker session grows the same turn tree, but its shoots also reach the board — and the board loops back to the root harder than anything else: every completed step returns control to the project scheduler, which grows a fresh tree for the next step or card.

{% raw %}

```mermaid
graph TD
  SCHED([Project scheduler]):::root
  W[Worker session — its own turn tree]
  CSA{{card.step.after}}:::hook
  WB{{worker.blocked}}:::hook
  BLOCKED([Card blocked]):::root
  YOU[You pause the project]
  PP{{project.paused}}:::hook
  STOP([Paused]):::root

  SCHED -->|picks the top ready card| W
  W -->|step completed or card moved| CSA
  CSA -->|next step, next worker| SCHED
  W -->|repeated crashes, or turns without progress| WB
  WB --> BLOCKED
  YOU --> PP
  PP -->|tree stops growing| STOP

  classDef hook fill:#fdece7,stroke:#b93000
  classDef root fill:#fff3cf,stroke:#c98d00
```

{% endraw %}

`card.step.after` is the loop-back shoot: it fires after any step change — a worker completing a step, a card moved to done or won't-do, or you dragging it on the board — and each step advance returns to the scheduler. `worker.blocked` fires when one card is blocked from further automatic dispatch after repeated worker crashes or too many turns that did not advance it; the project keeps running. `project.paused` fires only when you pause a project — PeckBoard never pauses one on its own.

## Outside the Tree

Six hooks are not part of any session's tree. `http.request.before` and `http.request.authed` serve plugin HTTP routes — public `/plugin-api/*` and signed-in `/api/plugin-ui/*` respectively — where the plugin owns the request end to end; this is how plugin pages like the diff viewer exist. Signed-in routes are served only for a plugin granted `user-authority`. `timer.tick` fires about every 30 seconds so a plugin can check its own timers and deadlines. `schedule.fire` delivers the schedules a plugin declares in its manifest, with the schedule's `name` as payload; a firing is skipped while the same schedule is still running or no plugin instance is free. `terminal.hosts.list` and `terminal.host.resolve` let a plugin such as [SSH Fleet]({{ "/plugins/ssh-fleet.html" | relative_url }}) offer hosts in the **New terminal** picker and supply the connection details at every connect, so core never stores a credential.

<details markdown="1">
<summary>Every hook at a glance</summary>

| Hook                      | Fires                                                   | Plugin can                         | Capability needed |
| ------------------------- | ------------------------------------------------------- | ---------------------------------- | ----------------- |
| `session.message.before`  | Before a chat message reaches the agent                 | Rewrite the text, or take the turn | `sessions-read`   |
| `session.prehatch.answer` | You answer a pre-hatch question card                    | Own the outcome                    | `sessions-write`  |
| `session.prehatch.cancel` | You cancel an in-flight pre-hatch                       | Own the fallback delivery          | `sessions-write`  |
| `mcp.tool.invoke`         | A plugin-owned tool is called                           | Own the call and return its result | —                 |
| `question.pending`        | A session surfaces a question for you                   | Observe                            | `questions`       |
| `session.user.answer`     | You answer a worker's `ask_user` question               | Observe                            | `questions`       |
| `session.agent.ended`     | An agent run completes or crashes                       | Observe                            | `sessions-read`   |
| `card.step.after`         | After a card changes step                               | Observe                            | `cards`           |
| `worker.blocked`          | A card is blocked after repeated crashes or no progress | Observe                            | `projects`        |
| `project.paused`          | You pause a project                                     | Observe                            | `projects`        |
| `http.request.before`     | A public `/plugin-api/*` request arrives                | Own the request and response       | —                 |
| `http.request.authed`     | A signed-in `/api/plugin-ui/*` request arrives          | Own the request and response       | —                 |
| `timer.tick`              | About every 30 seconds                                  | Observe                            | —                 |
| `schedule.fire`           | One of the plugin's manifest schedules is due           | Run its scheduled work             | —                 |
| `terminal.hosts.list`     | The **New terminal** host picker opens                  | List its hosts                     | `ssh`             |
| `terminal.host.resolve`   | A terminal connects or reconnects to one of its hosts   | Return the connection details      | `ssh`             |

</details>
